use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "rencord-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn add(&self, id: &str, bytes: &[u8]) -> PathBuf {
        let dir = self.0.join(id);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"api_version":1,"id":"{id}"}}"#),
        )
        .unwrap();
        fs::write(dir.join("plugin.wasm"), bytes).unwrap();
        dir
    }
    fn scan(&self) -> External {
        let mut host = External::default();
        host.reload(&self.0);
        host
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn module(body: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module (memory (export "memory") 1)
        (func (export "before_send") (param i32) (result i64) {body}))"#
    ))
    .unwrap()
}

fn start(host: &mut External, index: usize) {
    host.enable(index);
    host.enable(index);
}

#[test]
fn discovery_and_confirmation_are_separate() {
    let tree = Tree::new();
    let path = tree
        .add("example", &module("i64.const 0"))
        .join("plugin.wasm");
    fs::remove_file(&path).unwrap();
    let mut host = tree.scan();
    assert_eq!(host.entries.len(), 1);
    assert!(host.entries[0].hash.is_none());
    fs::write(&path, module("i64.const 0")).unwrap();
    host.enable(0);
    assert!(host.entries[0].pending && !host.entries[0].enabled());
    fs::write(&path, module("unreachable")).unwrap();
    host.enable(0);
    assert!(host.entries[0].failed && !host.entries[0].enabled());
    start(&mut host, 0);
    assert!(host.entries[0].enabled());
    host.reload(&tree.0);
    assert!(!host.entries[0].enabled());
    assert_eq!(host.active, 0);
}

#[test]
fn duplicate_ids_and_oversized_files_fail_closed() {
    let tree = Tree::new();
    let a = tree.add("one", &[]);
    let b = tree.add("two", &[]);
    fs::copy(a.join("manifest.json"), b.join("manifest.json")).unwrap();
    assert!(tree.scan().entries.is_empty());
    fs::File::create(b.join("manifest.json"))
        .unwrap()
        .set_len(MANIFEST as u64 + 1)
        .unwrap();
    fs::File::create(a.join("plugin.wasm"))
        .unwrap()
        .set_len(MODULE as u64 + 1)
        .unwrap();
    let mut host = tree.scan();
    assert_eq!(host.entries.len(), 1);
    host.enable(0);
    assert!(host.entries[0].failed && host.entries[0].hash.is_none());
    assert!(Guest::new(&vec![0; MODULE + 1]).is_none());
}

#[test]
fn links_are_skipped() {
    let tree = Tree::new();
    let dir = tree.add("test", &[]);
    let link = dir.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("plugin.wasm"), &link).unwrap();
    #[cfg(windows)]
    if let Err(err) = std::os::windows::fs::symlink_file(dir.join("plugin.wasm"), &link) {
        if err.raw_os_error() == Some(1314) {
            return;
        }
        panic!("{err}");
    }
    assert!(read(&dir, "link", MODULE).is_none());
}

#[test]
fn preflight_refuses_imports_starts_and_large_declarations() {
    for declaration in [
        r#"(import "host" "quest" (func))"#,
        r#"(import "wasi_snapshot_preview1" "fd_read" (func))"#,
        "(func $init unreachable) (start $init)",
        "(memory 257)",
        "(memory 1 257)",
        "(memory 1) (memory 1)",
        "(table 4097 funcref)",
        "(table 1 4097 funcref)",
    ] {
        let bytes = wat::parse_str(format!("(module {declaration})")).unwrap();
        assert!(preflight(&bytes).is_none(), "{declaration}");
    }
}

#[test]
fn malformed_results_and_traps_disable_without_changing_text() {
    for body in [
        "unreachable",
        "(loop br 0) unreachable",
        "i32.const 256 memory.grow drop i64.const 0",
        "i64.const -1",
        "i64.const 16385",
        "i64.const 281474976710657",
        "i32.const 0 i32.const 255 i32.store8 i64.const 1",
    ] {
        let tree = Tree::new();
        tree.add("bad", &module(body));
        let mut host = tree.scan();
        start(&mut host, 0);
        let mut text = "original".to_owned();
        for i in 1..=3 {
            host.filter(false, &mut text);
            assert_eq!(text, "original");
            assert_eq!(host.entries[0].enabled(), i < 3, "{body}");
        }
        assert!(host.entries[0].failed);
        assert!(host.take_failure());
        assert!(!host.take_failure());
        assert_eq!(host.active, 0);
    }
}

#[test]
fn account_change_discards_guest_and_pending_confirmation() {
    use discord::model::Id;
    let tree = Tree::new();
    let bytes = wat::parse_str(
        r#"(module (memory (export "memory") 1)
        (func (export "before_edit") (param i32) (result i64) i64.const 1))"#,
    )
    .unwrap();
    tree.add("running", &bytes);
    tree.add("waiting", &bytes);
    let mut host = crate::Rencord::load(None);
    host.set_me(Some(Id(1)));
    host.external.reload(&tree.0);
    start(&mut host.external, 0);
    host.external.enable(1);
    let mut text = "sample".to_owned();
    assert!(host.before_edit(Id(5), &mut text));
    assert_eq!(text, "s");
    host.set_me(Some(Id(2)));
    assert!(host.external.entries().is_empty());
    assert_eq!(host.external.active, 0);
    let mut text = "sample".to_owned();
    assert!(host.before_edit(Id(5), &mut text));
    assert_eq!(text, "sample");
}

#[test]
fn aggregate_reservation_and_missing_hook() {
    let tree = Tree::new();
    let bytes = module("i32.const 0 i32.const 65 i32.store8 i64.const 1");
    for i in 0..5 {
        tree.add(&format!("p{i}"), &bytes);
    }
    let mut host = tree.scan();
    for i in 0..5 {
        start(&mut host, i);
    }
    assert_eq!(host.active, 4);
    assert!(!host.entries[4].enabled());
    host.disable(0);
    start(&mut host, 4);
    assert!(host.entries[4].enabled());
    let mut text = "hello".to_owned();
    host.filter(true, &mut text);
    assert_eq!(text, "hello");
    host.filter(false, &mut text);
    assert_eq!(text, "A");
}

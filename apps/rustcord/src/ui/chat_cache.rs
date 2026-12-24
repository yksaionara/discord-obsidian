//! What the message list keeps between frames instead of rebuilding it on
//! every frame: parsed markdown per message content.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use discord::model::Id;

use crate::markdown::{self, Block};

/// Parsed messages kept at once: more than a few screenfuls, so scrolling
/// back through recent messages stays parsed, without growing without bound.
const MAX_PARSED: usize = 512;

#[derive(Default)]
pub(crate) struct ChatCaches {
    markdown: MarkdownCache,
}

impl ChatCaches {
    /// The parsed `text` of `message`, parsed again only when the content
    /// changes. The same `Rc` comes back on a hit, so the caller can borrow
    /// the blocks instead of copying them.
    pub(crate) fn blocks(&mut self, message: Id, text: &str) -> Rc<Vec<Block>> {
        self.markdown.blocks(message, text)
    }
}

/// Parsed blocks per message and content hash. An edit hashes differently, so
/// the next frame parses the new text; the old entry only takes room until the
/// oldest entries are evicted at the cap.
#[derive(Default)]
struct MarkdownCache {
    entries: HashMap<(Id, u64), Entry>,
    /// Insertion order, oldest first, for eviction.
    order: VecDeque<(Id, u64)>,
}

struct Entry {
    /// The text these blocks were parsed from, checked on a hit so that a
    /// hash collision re-parses instead of drawing another message's blocks.
    text: String,
    blocks: Rc<Vec<Block>>,
}

impl MarkdownCache {
    fn blocks(&mut self, message: Id, text: &str) -> Rc<Vec<Block>> {
        let key = (message, content_hash(text));
        if let Some(entry) = self.entries.get(&key) {
            if entry.text == text {
                return entry.blocks.clone();
            }
        }
        self.make_room(key);
        let blocks = Rc::new(markdown::parse(text));
        let replaced = self.entries.insert(
            key,
            Entry {
                text: text.to_owned(),
                blocks: blocks.clone(),
            },
        );
        if replaced.is_none() {
            self.order.push_back(key);
        }
        blocks
    }

    /// Evicts the oldest entries until `key` fits, unless it already holds a
    /// slot (a collision overwrites in place and is already queued).
    fn make_room(&mut self, key: (Id, u64)) {
        if self.entries.contains_key(&key) {
            return;
        }
        while self.entries.len() >= MAX_PARSED {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

fn content_hash(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(message: u64, text: &str) -> (Id, u64) {
        (Id(message), content_hash(text))
    }

    #[test]
    fn the_same_content_is_parsed_once() {
        let mut cache = ChatCaches::default();
        let first = cache.blocks(Id(1), "**hi**");
        let again = cache.blocks(Id(1), "**hi**");
        assert!(
            Rc::ptr_eq(&first, &again),
            "the cached blocks are borrowed, not parsed again"
        );
        let other_message = cache.blocks(Id(2), "**hi**");
        assert!(
            !Rc::ptr_eq(&first, &other_message),
            "the key includes the message"
        );
    }

    #[test]
    fn a_content_change_invalidates_the_cached_blocks() {
        let mut cache = ChatCaches::default();
        let before = cache.blocks(Id(1), "old **text**");
        let after = cache.blocks(Id(1), "new **text**");
        assert!(!Rc::ptr_eq(&before, &after));
        assert_eq!(*after, markdown::parse("new **text**"));
        let after_again = cache.blocks(Id(1), "new **text**");
        assert!(Rc::ptr_eq(&after, &after_again));
        assert_eq!(
            cache.markdown.entries.len(),
            2,
            "the edited-away content stays until the cap evicts it"
        );
    }

    #[test]
    fn the_cache_evicts_the_oldest_entry_past_its_cap() {
        let mut cache = ChatCaches::default();
        for i in 0..MAX_PARSED {
            let _ = cache.blocks(Id(1), &format!("message {i}"));
        }
        assert_eq!(cache.markdown.entries.len(), MAX_PARSED);
        assert_eq!(cache.markdown.order.len(), MAX_PARSED);
        let newest = cache.blocks(Id(1), "one more");
        assert_eq!(cache.markdown.entries.len(), MAX_PARSED, "the cap holds");
        assert_eq!(
            cache.markdown.order.len(),
            MAX_PARSED,
            "each eviction drops exactly one queued key"
        );
        assert!(
            !cache.markdown.entries.contains_key(&key(1, "message 0")),
            "the oldest made room"
        );
        assert!(cache.markdown.entries.contains_key(&key(1, "message 1")));
        assert!(cache.markdown.entries.contains_key(&key(1, "one more")));
        assert_eq!(*newest, markdown::parse("one more"));
    }

    #[test]
    fn a_hash_collision_reparses_the_right_text_in_place() {
        let mut cache = ChatCaches::default();
        let collided = key(1, "wanted");
        cache.markdown.entries.insert(
            collided,
            Entry {
                text: "something else".into(),
                blocks: Rc::new(markdown::parse("something else")),
            },
        );
        cache.markdown.order.push_back(collided);
        let got = cache.blocks(Id(1), "wanted");
        assert_eq!(*got, markdown::parse("wanted"));
        assert_eq!(cache.markdown.entries.len(), 1);
        assert_eq!(
            cache.markdown.order.len(),
            1,
            "the overwritten key isn't queued twice"
        );
    }
}

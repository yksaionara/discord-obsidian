# External WebAssembly plugins

Put a folder containing `manifest.json` and `plugin.wasm` under `plugins/` next to
`rencord.json`. The original WASM plugin contribution is by ZroIsHere. Open
**Rencord Plugins → Your Plugins** and choose **Reload** to rescan. Reload
turns off all external plugins, as do logout, switching accounts and restarting.
Discovery reads only manifests. **Enable** shows the module's SHA-256. Compare
it with a trusted copy before confirming. Confirmation checks the bytes again.
The running copy stays in memory until disabled or reloaded. Files are never
watched, unpacked or automatically updated.

**Only enable trusted code.** Plugins can read and rewrite text before sending
or editing it, including DMs. A plugin can remember private text and insert it
into a later message. There are no imports, WASI, start functions, host actions,
incoming events, attachments or account data in the API.

Version 1 uses a manifest such as `{"api_version":1,"id":"example"}`. Use only
these two fields. IDs are 1–48 lowercase ASCII letters, digits, underscores or
hyphens. Duplicate IDs are skipped. Plugins run in ID order after built-ins.
Export one wasm32 memory named `memory` and at least one of `before_send` and
`before_edit`. Both receive the byte count as i32. Reserve the first 16 KiB of
memory for raw UTF-8 input at offset zero, without a terminator. Return i64
zero to leave it alone, or `(offset << 32) | byte_count` for replacement UTF-8.
For example, this module replaces the first ASCII lowercase a at the start of
a message with an uppercase A. Compile the WAT to a binary before installing.

```wat
(module
  (memory (export "memory") 1)
  (func (export "before_send") (param $len i32) (result i64)
    (if (i32.eq (i32.load8_u (i32.const 0)) (i32.const 97))
      (then (i32.store8 (i32.const 0) (i32.const 65))
            (return (i64.extend_i32_u (local.get $len)))))
    (i64.const 0)))
```

The scan accepts up to 64 directory entries, 64 KiB per manifest and 1 MiB
per module. Four guests can run, each with 16 MiB linear memory, one table
of up to 4,096 elements, 128 call levels and 100,000 fuel per call. The host
applies wasmi strict limits and caps types at 1,024, functions at 2,048, globals
at 256, exports at 64, data and element segments at 128 each, locals at 16,384
total and each function body at 64 KiB. Empty inputs and inputs above 16 KiB
are skipped. Output must fit 16 KiB and 2,000 UTF-16 units and contain
non-whitespace text. Bad results and traps leave the previous text intact.
Three failures disable the plugin.

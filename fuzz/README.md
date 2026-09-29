# fuzz

bolero harnesses, one crate per parser entry point, each with its own empty
`[workspace]` so bolero stays out of the boot-manager build. Same shape as the
Ur Project's test-fuzz harnesses.

| harness          | input                        | property beyond "no panic"                       |
|------------------|------------------------------|--------------------------------------------------|
| `meta-parse`     | a `<kver>.meta` sidecar      | render then parse round-trips                    |
| `config-parse`   | `/etc/boot-manager.toml`     | an accepted config is one `update` can act on    |
| `entry-id`       | a `LoaderEntryDefault` value | ours only under our token; a written id reads back |
| `efivar-decode`  | raw efivarfs bytes           | never empty or NUL-bearing; firmware encoding round-trips |
| `kernel-cmdline` | `/etc/kernel/cmdline`        | one single-spaced line, stable when reread       |

Random-input smoke test (stable rust, one second):

```
cd fuzz/meta-parse && cargo test
```

Coverage-guided, with the AFL that bolero bundles:

```
cd fuzz/meta-parse
cp -rL seed_corpus/meta_parse corpus
cargo bolero test meta_parse --engine afl --rustc-bootstrap --corpus-dir corpus \
    --engine-args=-m --engine-args=none
```

AFL needs `/proc/sys/kernel/core_pattern` to be `core`. A crash lands under
`tests/__fuzz__/`; its minimized input goes into `seed_corpus/` with the fix,
so it replays forever.

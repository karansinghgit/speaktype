# Vendored source

## tinyasr

The speech recognition runtime for the TinyASR models.

- **Source:** https://github.com/dkaraush/tinyasr
- **Commit:** `c2e03f26442ab2e4b9e14c3919a85eede2f86d84` (2026-12-29, version 0.1.0)
- **License:** Apache-2.0, in [`tinyasr/LICENSE`](tinyasr/LICENSE). Upstream has no NOTICE file and no copyright headers in its source files.
- **Copied:** `src/`, `include/`, `Cargo.toml` and `LICENSE`, unmodified except for the two changes below.
- **Changed:**
  - `tinyasr/src/model.rs`: one added line, `#[allow(dead_code)]` on `LangInfo::code0`. Only the C API, which SpeakType doesn't enable, reads that field. Cargo shows warnings for path dependencies, and our CI treats them as errors.
  - `tinyasr/src/lid/gemm.rs`: an extra blank line removed from the end of the file, for `git diff --check`. Whitespace only.
- **Left out:** `models/`, `web/`, `README.md`, the benchmark pages and `.gitignore`. SpeakType downloads its model from Hugging Face (see `src/models.rs`).

It's copied here for two reasons:

- Upstream's Git repository contains every model, so a Git dependency can download up to 2 GB.
- The 0.1.0 release on crates.io is GPL-3.0 and has an older API. Upstream moved to Apache-2.0 on 2026-12-29.

Upstream credits [Silero VAD](https://github.com/snakers4/silero-vad) (MIT) for voice activity detection.

To update, copy the same files from a newer commit, check that its license is still Apache-2.0, change the commit above, and make those two changes again if they are still needed. Avoid any other edits. If one is unavoidable, describe it here and mark the changed file, as the license requires.

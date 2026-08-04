# AGENTS.md

`zephyr-lang-rust` provides Rust language support for the Zephyr RTOS. It is consumed as a
Zephyr *module* (`name: lang-rust`, see `zephyr/module.yml`): the Rust crates in `zephyr/`,
`zephyr-sys/`, `zephyr-build/`, and `zephyr-macros/` are compiled into a `staticlib` that is
linked into a Zephyr firmware image. Applications live in `samples/` and tests in `tests/`; both
are built and run as Zephyr apps (typically in QEMU/Renode emulation, not natively). See
`README.rst` and `.github/workflows/build.yml` for the canonical build/lint/test commands.

## Cursor Cloud specific instructions

### West workspace layout (important, non-obvious)
- This repo is checked out at `/workspace`, but a Zephyr build needs a **west workspace** with
  `zephyr/` and the HAL modules as sibling directories. That workspace is at
  `/home/ubuntu/zephyrproject`, and the repo is symlinked into it as `zephyr-lang-rust`
  (`/home/ubuntu/zephyrproject/zephyr-lang-rust -> /workspace`).
- Run all `west` / `twister` commands **from `/home/ubuntu/zephyrproject`** (or any subdir of it).
  Running them directly inside `/workspace` fails, because `/workspace`'s real parent (`/`) is not
  writable, so `.west` cannot live there. Refer to the source tree as
  `zephyr-lang-rust/...` from the workspace root. Editing files under `/workspace` (or through the
  symlink) is equivalent — same inode.
- Zephyr itself is pinned to whatever `west update` last fetched (branch `main`). To move it
  forward run `west update` from the workspace; it is intentionally **not** part of the startup
  script so builds stay reproducible and offline-friendly.

### Environment
- A login shell (`bash -l`) exports the needed vars via `~/.bashrc`: it prepends the west venv
  (`/home/ubuntu/zephyr-venv/bin`) to `PATH` and sets `ZEPHYR_BASE`,
  `ZEPHYR_SDK_INSTALL_DIR=/home/ubuntu/zephyr-sdk-1.0.1`, and `ZEPHYR_TOOLCHAIN_VARIANT=zephyr`.
  Non-login/`sh` invocations do not read `~/.bashrc`, so export those manually if you spawn a raw
  shell.
- Python tooling (west + Zephyr `scripts/requirements.txt`) is installed in the venv, not system
  Python. QEMU is provided by the Zephyr SDK host tools, not apt.
- The Rust toolchain must be **>= 1.85** (the `zephyr` crate pins `rust-version = "1.85"`); the
  environment ships stable `1.97+`. The cross-compile targets (e.g. `thumbv7m-none-eabi`,
  `riscv32i-unknown-none-elf`) and `clippy`/`rustfmt` are (re)ensured by the startup script.

### Build / run / lint / test
Run from `/home/ubuntu/zephyrproject`:
- Build a sample: `west build -p always -b qemu_cortex_m3 -s zephyr-lang-rust/samples/hello_world -d build_hello`
- Run it in QEMU: `west build -d build_hello -t run` (prints
  `Hello world from Rust on qemu_cortex_m3`; QEMU does not self-exit, so wrap with `timeout`).
- Clippy runs automatically as a build target (`-D warnings`); it does not need a separate step.
- Lint formatting (from `/workspace`, matching CI): for each `Cargo.toml`, `cargo fmt --check` in
  its directory.
- Tests + samples via twister:
  `zephyr/scripts/twister -M all -T zephyr-lang-rust/samples -T zephyr-lang-rust/tests -p qemu_cortex_m3 -p qemu_riscv32`.
  The full CI board matrix is in `etc/platforms.txt` (some boards need Renode, which is not
  installed here — QEMU boards work out of the box).

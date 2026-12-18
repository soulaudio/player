# ADR 0020: Device firmware operations run in-process over pure-Rust USB

- Status: Accepted
- Date: 2026-12-17
- Enforced by: `hardware_slice_runs_no_external_process` and `flasher_depends_on_no_external_toolchain` in `crates/soul-player-host/tests/architecture.rs`

## Context

The dev-only hardware device manager talks to a connected Soul Audio device over USB: it reads the
device's identity and diagnostics and, in a later phase, flashes firmware. The obvious shortcut for
flashing is to shell out to an existing tool (dfu-util, probe-rs, STM32CubeProgrammer) or to link
libusb through `rusb`. Either choice makes the end user install and maintain a separate toolchain,
and a bare `std::process::Command` to a flasher is easy to add without anyone noticing the dependency
it drags in. The feature must "just work" on a plain machine with nothing extra installed.

## Decision

Every device and firmware operation runs in-process over a pure-Rust USB stack. The `src/hardware`
slice of `soul-player-host` invokes no external process (no `std::process::Command`), and the crate's
resolved dependency closure contains none of `probe-rs`, `rusb`, `libusb1-sys`, `libusb-sys`, or
`dfu-libusb`. The sanctioned stack is `nusb` (the pure-Rust USB library) plus `dfu-core` / `dfu-nusb`
for flashing. A genuine, audited exception to the process rule carries a `// arch-allow:` marker with
a reason.

## Consequences

- The player ships a self-contained flasher: the user plugs the device in and clicks Update, with no
  cargo, probe-rs, dfu-util, or STM32CubeProgrammer to install.
- Two tests name this ADR in their failure messages: a source scan of `src/hardware/**` for a process
  call, and a `cargo metadata` closure check for the forbidden crates. The closure check skips
  (rather than failing spuriously) when cargo cannot run offline, exactly as the ADR 0002 and 0017
  tests do; CI always has the graph.
- `nusb`'s pure-Rust hotplug and transfers cover enumerate, diagnose, and DFU flash, so the
  constraint costs no capability.

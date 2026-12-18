//! Dev harness: flash a firmware image to the Listener over USB DFU, printing
//! progress: the autonomous Stage-E / Phase-3b-E path that exercises the real
//! `firmware_flash::update_firmware` host flow WITHOUT the GPU UI (Rune exposes no
//! UI-Automation tree; see the player-device-manager memory note on driving the UI).
//!
//! Usage:
//!   cargo run --manifest-path crates/soul-player-host/Cargo.toml \
//!     --example dfu_flash -- <path-to-active.bin> [vid_hex] [pid_hex]
//!
//! `<active.bin>` is the raw ACTIVE-slot image (the app linked at 0x08040000,
//! `objcopy -O binary`). Defaults: vid=1209 pid=0001. On success the device wrote
//! the image and rebooted onto it on trial (embassy-boot rolls back if it never
//! confirms, so a bad image cannot brick).

use std::sync::mpsc;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: dfu_flash <active.bin> [vid_hex] [pid_hex]");
    let vid = args.next().map_or(0x1209, |s| parse_hex(&s));
    let pid = args.next().map_or(0x0001, |s| parse_hex(&s));

    let firmware = std::fs::read(&path).expect("read firmware .bin");
    println!(
        "flashing {} bytes to {vid:#06x}:{pid:#06x} over USB DFU…",
        firmware.len()
    );

    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        soul_player_host::firmware_flash::update_firmware(vid, pid, &firmware, tx)
    });

    for progress in rx {
        println!("  {progress:?}");
    }

    match worker.join().expect("flasher thread panicked") {
        Ok(()) => println!("DONE: device wrote the image and is rebooting onto it (trial)."),
        Err(e) => {
            eprintln!("FAILED: {e}");
            std::process::exit(1);
        }
    }
}

fn parse_hex(s: &str) -> u16 {
    u16::from_str_radix(s.trim_start_matches("0x"), 16).expect("vid/pid must be hex, e.g. 1209")
}

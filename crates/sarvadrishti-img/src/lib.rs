//! sarvadrishti-img — Android virtual-device image forensics.
//!
//! Ye crate **sirf parse karta hai**, kuch emulate nahi karta. Har module ek
//! on-disk format ke liye ek narrow contract deta hai, taaki emulator core
//! (Phase 2) in parsers ko alag se test kar sake.
//!
//! Formats jo verified hain (2026-11-26, real SDK revision 17 image):
//! - `gpt`     : protective MBR + GPT partition table (`system.img`, `vendor.img`)
//! - `lp`      : liblp `super` metadata (geometry 0x616c4467, header 0x414c5030)
//! - `lz4`     : Android legacy block stream (0x184C2102) + modern frame (0x184D2204)
//! - `cpio`    : `newc` (070701/070702) ramdisk archive
//! - `qcow2`   : writable AVD overlays (`userdata-qemu.img.qcow2`)
//! - `bzimage` : `kernel-ranchu` x86 boot header
//! - `avd`     : `config.ini` / `hardware-qemu.ini`
//! - `plan`    : config se device plan derive karna (measured QEMU argv ka mirror)
//! - `kallsyms`: decompressed kernel image se compressed symbol table nikalna

pub mod avd;
pub mod bzimage;
pub mod cpio;
pub mod gpt;
pub mod kallsyms;
pub mod lp;
pub mod lz4;
pub mod plan;
pub mod qcow2;

pub use avd::{Ini, IniError};
pub use gpt::{GptError, Partition};
pub use lp::{Extent, LogicalPartition, LpError, SuperLayout};
pub use lz4::Lz4Error;
pub use plan::{DevicePlan, DeviceRole};

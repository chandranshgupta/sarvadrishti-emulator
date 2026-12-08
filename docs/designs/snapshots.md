# Snapshots & Forensic Reproducibility Subsystem Design

## Problem & Goal
Cold-booting Android 13 on WHPX takes >30 seconds even on fast hosts, and forensic malware analysis requires deterministic rollback to a clean post-boot state (`sys.boot_completed=1`) before each APK run, plus capturing full memory + device state at crash or detection points.

## Current State
- `DiskLayer` (`crates/sarvadrishti-virtio/src/disk_layer.rs`) already provides copy-on-write (CoW) overlays for `system.img`, `encryptionkey.img`, and `userdata-512m.img`, isolating guest writes from base images.
- `sarvadrishti-hv` has `mem_carve` (`--carve-ram`) for dumping/scanning guest RAM (`DEX` headers and ASCII strings), but no full VM snapshot save/restore (`vCPU registers` + `RAM` + `device state`).

## Design Requirements
1. **Snapshot Format (`.sarvadrishti-snap`)**:
   - Versioned header (magic, format version, RAM size, CPU count, SHA-256 of base disk images to prevent restoring against mismatched disks).
   - **Guest RAM**: Sparse/raw dump (or zstd-compressed chunks) of `GuestMemory` (`0..RAM_SIZE`).
   - **vCPU State**: All WHPX architectural registers (`RAX..R15`, `RIP`, `RSP`, `RFLAGS`, `CR0/2/3/4/8`, `EFER`, segment descriptors, `GDTR/IDTR/LDTR/TR`, `MSR`s, `APIC` state).
   - **Device State (`serde` JSON/bincode)**: `Legacy` (`PIC`, `PIT`, `UART`, `RTC`), `HPET`, `IOAPIC`, `GoldfishPipe` (open pipe IDs/types), `PciBus` BARs, `VirtioPci` queue rings (`desc_addr`, `avail_addr`, `used_addr`, `last_avail`, `used_idx`, `driver_features`, `status`), and `DiskLayer` CoW dirty blocks.
2. **Consistency Invariant**:
   - Pause all vCPUs (exit run loop cleanly), flush pending `DiskLayer` writes, serialize device + vCPU + RAM state, then resume.
   - Never restore a snapshot if the base disk SHA-256 or RAM size differs; fail explicitly.

## Detailed Implementation Plan
1. **Register Save/Restore in `sarvadrishti-hv`**: Add `Partition::save_regs(vcpu) -> VcpuSnapshot` and `Partition::restore_regs(vcpu, &VcpuSnapshot)` covering GP, control, segment, descriptor-table, and MSR registers via `WHvGetVirtualProcessorRegisters` / `WHvSetVirtualProcessorRegisters`.
2. **Device `Serialize`/`Deserialize`**: Derive `serde::Serialize, Deserialize` on `Legacy`, `Hpet`, `IoApic`, `PciBus`, `VirtioPci`, and `Queue` (`crates/sarvadrishti-dev`, `crates/sarvadrishti-virtio`).
3. **CLI Flags (`sarvadrishti-cli`)**: Add `--save-snapshot <dir>` (save on boot-complete or exit) and `--load-snapshot <dir>` (skip `bzImage` load, map RAM + restore registers + devices, enter run loop directly).
4. **Sarvadrishti Integration**: Wire `EngineConfig.snapshot_path` in `aiagent/engine/command_builder.py` so each forensic case boots from a verified clean snapshot in <2 seconds.
5. **Verification**: Round-trip test saving a mid-boot snapshot and restoring it with identical `RIP`, `CR3`, `IOAPIC` routes, and live `adb shell id` response.

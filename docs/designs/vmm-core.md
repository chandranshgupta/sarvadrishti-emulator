# VMM Core Subsystem Design (`sarvadrishti-hv`, `sarvadrishti-loader`, `sarvadrishti-dev`)

## Problem & Goal
`sarvadrishti` boots an unmodified Android 13 x86_64 system image (`kernel-ranchu` Linux 5.15, `ramdisk.img`, `system.img`, `encryptionkey.img`, `userdata-512m.img`) on Windows WHPX. The VMM core must manage guest memory, vCPU execution/exits, ACPI/bootloader setup, interrupt routing, and legacy/Goldfish platform devices with deterministic timing and zero silent failures.

## Current Architecture
- **`sarvadrishti-hv`**: WHPX partition (`Partition`), 1 GiB guest RAM (`GuestMemory`), LAPIC page (`0xFEE0_0000`), exit loop handling `IoPort`, `Memory` (MMIO decode via `mmio_decode.rs`), `Cpuid`, `Msr`, `Halt`, `Canceled`, `InterruptWindow`, CR3 page-walk, and `mem_carve` (DEX + ASCII RAM carving).
- **`sarvadrishti-loader`**: `bzImage` loader (`0x10_0000`), initrd + `bootconfig` (`0x800_0000`), ACPI tables (`RSDP -> XSDT -> MADT (+IO-APIC) + FADT (SCI_INT=9) + HPET + DSDT`). `DSDT` defines `\_SB_.PCI0` (`_PRT` slots 1..9 -> GSIs 5..7, 14, 15, 11..13, 16) and `GFSH0003` (`0xD001_0000..0xD001_2000`, GSI 10).
- **`sarvadrishti-dev`**: 8259 PIC, 8254 PIT, 16550 serial (`ttyS0`), CMOS RTC (`IRQ 8`), HPET (`0xFED0_0000`), IO-APIC (`0xFEC0_0000`, 24 pins), and `GoldfishPipe` v2 (`0xD001_0000`, `MAX_BUFFERS = 336`, `rw_meta_offsets` `0x10/0x14/0x18`, `PipeError` `-1..-4`, `GLProcessPipe`, `qemud:boot-properties`, `qemud:sensors`, `qemud:camera`, keep-open HAL pipes).

## Key Gaps & Trade-offs
1. **Single vCPU & 1 GiB RAM**: Multi-app Android 13 workloads (`Zygote`, `system_server`, games like `shadow-fight-2`) experience high memory pressure and CPU contention on 1 vCPU / 1 GiB.
   - Option A: Keep 1 vCPU / 1 GiB as default, add `--cpus <n>` and `--memory-mb <n>` flags.
   - Option B: Raise defaults to 2 vCPUs / 2 GiB (requires SMP APIC startup IPI / SIPI handling in `sarvadrishti-hv` and MADT multi-LAPIC entries in `sarvadrishti-loader`).
2. **1 ms Cancel-Tick Overhead**: The ticker thread cancels vCPU 0 every 1 ms to poll timers and inject VirtIO IRQs, causing ~360k+ exits per 60s even when idle.
   - Option A: Keep 1 ms cancel-tick for WHPX (simple, works for single vCPU).
   - Option B: Event-driven wakeup from device threads using `WHvCancelRunVirtualProcessor` only when an IRQ or timer deadline fires.
3. **Hypervisor Portability**: `sarvadrishti-hv` currently targets WHPX (`Windows` only). Linux hosts require a `kvm-ioctls` backend behind a `Hypervisor` trait.

## Detailed Implementation Plan
1. **Configurable RAM (`--memory-mb`)**: Parameterize `loader::RAM_SIZE` in `crates/sarvadrishti-loader/src/lib.rs` and `e820` table generation in `write_boot_params`, defaulting to 2048 MiB when `--memory-mb` is passed.
2. **SMP vCPUs (`--cpus`)**: Add `madt_lapic_entry(apic_id)` loop in `crates/sarvadrishti-loader/src/acpi.rs`, handle `INIT`/`SIPI` delivery in `sarvadrishti-hv`, and spawn one worker thread per vCPU sharing `Arc<RwLock<GuestMemory>>` (or `UnsafeCell` page-aligned backing).
3. **Adaptive Tick / HLT Wait**: When the guest executes `Exit::Halt` with `RFLAGS.IF=1`, sleep until the next HPET/PIT deadline or device IRQ instead of spinning 1 ms cancel exits.
4. **Verification**: Extend `sarvadrishti-loader` unit tests for 2–4 LAPIC MADT checksums and 2 GiB e820 maps; verify SMP boot with `nproc` via `adb shell`.

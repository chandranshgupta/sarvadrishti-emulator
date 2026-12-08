# VirtIO Devices Subsystem Design (`sarvadrishti-virtio`)

## Problem & Goal
`sarvadrishti-virtio` provides the PCI bus (`0xCF8`/`0xCFC`), modern `VirtioPci` BAR0 transport, and VirtIO devices required by Android 13 x86_64: block storage, networking, GPU, input, multiport console, and socket transport (`vsock`).

## Current Architecture
- **PCI Bus (`pci.rs`)**: Type-1 config space with `PciFunction::virtio_modern` and `VirtioPci` (`VIRTIO_F_VERSION_1`).
- **Storage (`lib.rs`, `disk_layer.rs`)**: Up to 4 `virtio-blk` devices at slots 1, 6, 7, 8 (`0xD000_0000`, `0xD000_4000..0xD000_6000`, GSIs 5, 11, 12, 13) backed by `DiskLayer` (CoW overlay).
- **Network (`virtio_net.rs`, `net_host.rs`, `pcap_writer.rs`)**: Slot 2 (`0xD000_1000`, GSI 6). `HostNet` handles ARP, DHCP, ICMP, DNS sinkhole/NXDOMAIN, TCP `adbd` bridge, and `PcapWriter` capture.
- **Display & Input (`virtio_gpu.rs`, `virtio_input.rs`)**: Slot 3 (`0xD000_2000`, GSI 7, 720x1280) and slot 4 (`0xD000_3000`, GSI 14).
- **Console (`virtio_console.rs`)**: Slot 5 (`0xD000_7000`, GSI 15), 6 queues (`hvc0`, `ctl`, `hvc1` for `goldfish-logcat`).
- **Vsock (`virtio_vsock.rs`)**: Slot 9 (`0xD000_8000`, GSI 16), 3 queues, `GUEST_CID=3`, direct multi-client `127.0.0.1:5555 -> vsock:5555` `adbd` bridge.

## Key Gaps & Trade-offs
1. **`eth0` Configuration on Android 13**: Android 13 `ranchu` ignores DHCP on `eth0` unless `rild` (`libgoldfish-rild`) receives `+CGCONTRDP` from an AT modem on a named `virtio-console` `"modem"` port (`simee` pattern).
   - Option A: Add a `"modem"` named port (queues 6/7) to `virtio_console.rs` answering AT commands (`AT+CGCONTRDP` -> `10.0.2.15/24`, gw `10.0.2.2`, DNS `10.0.2.3`).
   - Option B: Keep `adb` over `virtio-vsock` (already working) and only add AT modem when forensic dynamic runs require guest cellular/IP telemetry.
2. **`virtio-net` Offload & NAT**: `HostNet` currently handles ARP/DHCP/ICMP/DNS-sinkhole + single-port TCP (`adbd`). Full malware dynamic analysis with internet/sinkhole HTTP/TLS requires general outbound TCP/UDP NAT (e.g., `smoltcp` or user-space socket proxy) gated by Sarvadrishti's offline/consent policy.
3. **`virtio-input` Multi-touch**: Current `VirtioInputMmio` needs `EV_ABS` (`ABS_MT_SLOT`, `ABS_MT_POSITION_X/Y`, `ABS_MT_TRACKING_ID`) + `qwerty2` keymap (`0627:0001`) for GUI tap/swipe/typing.

## Detailed Implementation Plan
1. **AT Modem Port (`virtio_console.rs`)**: Expand `MAX_NR_PORTS` to 3 (`hvc0`, named `"modem"` port, `hvc1`) and implement minimal AT responder (`AT`, `ATE0`, `AT+CPIN?`, `AT+CREG?`, `AT+CGACT?`, `AT+CGCONTRDP`) so `rild` brings `eth0` up with `10.0.2.15`.
2. **Multi-touch & Keyboard (`virtio_input.rs`)**: Expose `EV_ABS` axis ranges (`0..720`, `0..1280`) and `EV_KEY` (`BTN_TOUCH`, Android `qwerty2` keys) in `VirtioPci` config space (`select=0x12`), plus host injection queue.
3. **Outbound Sinkhole/NAT (`net_host.rs`)**: Add policy-gated UDP/TCP proxy mode (sinkhole by default in offline mode; controlled capture in online-consented mode).
4. **Verification**: Unit tests for AT `+CGCONTRDP` responses and `EV_ABS` config bytes; live check of `ip addr show eth0` and `input tap` via `adb shell`.

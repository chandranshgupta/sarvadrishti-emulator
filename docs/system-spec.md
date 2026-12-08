# Test machine specification

Recorded 2026-12-01 from Windows (CIM / Get-PhysicalDisk). Every benchmark row refers to this machine.

| Item | Value |
|---|---|
| Model | ASUS TUF Gaming F15 FX506HC_FX506HC (laptop) |
| CPU | Intel Core i5-11400H @ 2.70 GHz (Tiger Lake-H, 11th gen) |
| Physical cores / logical CPUs | 6 / 12 (hyper-threading on) |
| Max clock | 2688 MHz (as reported by Windows) |
| RAM | 15.7 GB |
| Discrete GPU | NVIDIA GeForce RTX 3050 Laptop GPU, driver 32.0.16.1088, 4 GB VRAM |
| Integrated GPU | Intel UHD Graphics, driver 31.0.101.5333 |
| Storage | Intel NVMe SSD 1 TB (SSDPEKNU010TZH), Samsung NVMe SSD 512 GB (MZVLQ512HBLU-00B00) |
| OS | Microsoft Windows 10 Pro, build 19045 |
| Virtualization | Hypervisor present (Windows Hypervisor Platform in use by sarvadrishti and the AVD) |

## What this means for the numbers

- This is a **mid-range laptop**, not a workstation. The results say what this class of machine
  can do, not what the best case is.
- The RTX 3050 is available to the host but **neither emulator uses it for rendering** in these runs:
  both use SwiftShader (CPU rendering). The GPU path (ANGLE) crashes for sarvadrishti; the AVD's GPU path was
  not measured.
- Pinning to 1–4 host cores is affinity on the 12 logical CPUs, so a "4 core" cell may use 2
  physical cores with hyper-threading.

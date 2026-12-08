# Benchmark method: fair comparison across CPU counts

## The rule

A comparison is fair only when **both sides get the same guest CPUs, the same host CPUs, the same
guest RAM, the same disk mode and the same GPU mode**. Every row in every report states all five.

Two knobs are separate and both are swept:

| Knob | Meaning | AVD | sarvadrishti |
|---|---|---|---|
| **guest vCPUs** | cores Android sees | `-cores N` | `--vcpus N` (**not implemented yet, fixed at 1**) |
| **host cores** | cores the emulator process may run on | CPU affinity mask | CPU affinity mask |

The sweep is guest vCPUs in {1, 2, 4} against host cores in {1, 2, 4, 6}. Cells that the tool
cannot run are written as `n/a` with the reason, not skipped silently.

## What was wrong with the earlier numbers

- **Fair pass:** the AVD ran at its defaults (4 vCPUs). sarvadrishti ran 1 vCPU. The AVD had 4× the CPUs.
- **Low-end pass:** the AVD was given 2 guest vCPUs (`-cores 2`). sarvadrishti still ran 1 vCPU, while only
  its host threads were pinned to 2 cores.
- **Sample size:** the AVD ran once in the fair pass and twice in the low-end pass. Three runs each is
  the minimum for a median.

So the earlier headline "sarvadrishti boots slower" mixes two effects and cannot be attributed. The fair
comparison needs guest vCPUs matched, which is only possible at 1 vCPU for now.

## Fair matrix (what can be run today)

| Guest vCPUs | Host cores | AVD | sarvadrishti |
|---|---|---|---|
| 1 | 1 | yes | yes (the one fair cell) |
| 1 | 2 | yes | yes |
| 2 | 2 | yes | n/a until SMP |
| 4 | 4 | yes | n/a until SMP |

The 1-vCPU row is the only apples-to-apples cell today. Its result is the honest baseline. The other
rows show how the AVD scales, so that once sarvadrishti gets SMP there is a target.

## Protocol per cell

1. Pristine data disks (`target/disks/pristine`) for both; sarvadrishti runs copy-on-write, the AVD `-read-only`.
2. Same guest RAM on both sides (set explicitly; never default).
3. Host affinity set on the emulator process(es) before the first boot instruction runs, and
   verified by reading the mask back.
4. Clock: process launch -> `sys.boot_completed` (polled every 0.2 s, every adb call time-boxed).
5. Settle 20 s, then Settings cold start 3× (`am start -W`, `TotalTime`).
6. Peak working set of every emulator process (host RAM).
7. **N = 3 runs per cell**, report median and min–max. A cell with a timeout is reported as such.
8. Clean shutdown between runs; the script fails if an emulator is still alive.

## Output (per row)

`scenario, guest_vcpus, host_cores, host_mask, guest_ram_mb, disk, gpu, run, boot_ms,
app_start_ms, peak_host_mb` plus the machine: CPU model, physical cores, RAM, Windows build.

## Caveats the report must print

- The host has 6 physical cores / 12 threads. Pinning to 1–4 host cores is affinity, not hardware.
  Hyper-threading siblings share a core, so 6 "cores" in the sweep means 6 threads.
- Thermal state and background load change boot times by tens of percent. Run each cell back to
  back and note any other load.
- SwiftShader (CPU) is the only working GPU mode for sarvadrishti; the AVD is run with the same mode
  (`swiftshader_indirect`) so the GPU is not a hidden variable.

## Script

`scripts/cores.sh` runs the matrix above. It refuses to run an sarvadrishti cell with `guest_vcpus != 1`
until `--vcpus` exists, and records each `n/a` in the output with the reason.

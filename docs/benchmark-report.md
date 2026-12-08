# sarvadrishti vs Android Emulator: CPU-matched benchmark (complete sweep, 72 of 72 rows)

Raw data: `docs/benchmark-raw-final.csv`. Method: `docs/benchmark-method.md`. Machine: `docs/system-spec.md`
(ASUS TUF F15, i5-11400H 6 cores / 12 threads, 15.7 GB RAM, Windows 10 Pro 19045).

## Setup (identical for both engines)

- Guest RAM 3072 MB on both sides, set explicitly.
- Disks: copy-on-write from the same pristine AVD images (sarvadrishti `--disk`, AVD `-read-only`).
- GPU: SwiftShader (CPU) on both sides. The RTX 3050 is not used by either engine in these runs.
- Host cores limited by CPU affinity; the mask was read back and recorded for every row.
- Boot: process launch to `sys.boot_completed`, polled every 0.2 s.
- Settings cold start: median of three `am start -W` runs after a settle period.
- Peak host RAM: summed peak working set of the emulator processes.
- Runs per cell: 3. Failures are counted separately, not dropped.

## Results (median of successful runs)

`Failed` = runs that did not reach `sys.boot_completed` (sarvadrishti: guest kernel panic; AVD: no boot within
500 s). `n/a` = not runnable: sarvadrishti has one vCPU, so its 2- and 4-vCPU rows cannot exist.

| Engine | Guest vCPUs | Host cores | Boot (ms) | Settings (ms) | Peak host MB | Failed |
|---|---|---|---|---|---|---|
| sarvadrishti | 1 | 1 | 76462 (1 of 3 ok) | 989 | ~4575 | **2** |
| sarvadrishti | 1 | 2 | 89289 | 2106 | 4265 | 0 |
| sarvadrishti | 1 | 4 | 87379 | 2091 | 4318 | 0 |
| sarvadrishti | 1 | 6 | 69561 | 1435 | 4389 | 0 |
| sarvadrishti | 2 / 4 | any | n/a | n/a | n/a | — |
| AVD | 1 | 1 | 62634 | 4594 | 4080 | 0 |
| AVD | 1 | 2 | 55231 | 2992 | 4096 | 0 |
| AVD | 1 | 4 | 52667 | 2305 | 4100 | 0 |
| AVD | 1 | 6 | 48151 | 1899 | 4169 | 0 |
| AVD | 2 | 1 | 205445 | n/a (no timing) | 3885 | 0 |
| AVD | 2 | 2 | 78259 | 7152 | 4077 | 0 |
| AVD | 2 | 4 | 64428 | 5261 | 3971 | 0 |
| AVD | 2 | 6 | 79363 | 5834 | 4079 | 0 |
| AVD | 4 | 1 | 472127 (1 of 3 ok) | n/a (no timing) | 2521 | **2** |
| AVD | 4 | 2 | 142143 | n/a (no timing) | 3449 | 0 |
| AVD | 4 | 4 | 65846 | 3329 | 4146 | 0 |
| AVD | 4 | 6 | 46790 | 2483 | 4193 | 0 |

## Multi-vCPU rows (sarvadrishti `--vcpus`, added after SMP landed; AVD rows are the stored baseline)

Median of 3 runs. sarvadrishti 1-host-core rows failed 3/3 (the 1-core timer panic, build before the fix).

| Guest vCPUs | Host cores | sarvadrishti boot | AVD boot | sarvadrishti Settings | AVD Settings | sarvadrishti peak MB | AVD peak MB |
|---|---|---|---|---|---|---|---|
| 2 | 1 | failed 3/3 | 205 s | — | no timing | — | 3885 |
| 2 | 2 | 73.8 s | 78.3 s | 1.96 s | 7.15 s | 4346 | 4077 |
| 2 | 4 | 66.0 s | 64.4 s | 1.69 s | 5.26 s | 4457 | 3971 |
| 2 | 6 | 54.7 s | 79.4 s | 1.59 s | 5.83 s | 4418 | 4079 |
| 4 | 1 | failed 3/3 | 472 s (1 of 3 ok) | — | no timing | — | 2521 |
| 4 | 2 | 147.2 s | 142.1 s | no timing | no timing | 4176 | 3449 |
| 4 | 4 | 65.4 s | 65.8 s | 1.21 s | 3.33 s | 4472 | 4146 |
| 4 | 6 | 62.9 s | 46.8 s | 1.08 s | 2.48 s | 4487 | 4193 |

Reading: with equal CPUs, sarvadrishti now boots about as fast as the AVD (faster at 2 vCPU / 6 cores, slower
at 4 vCPU / 6 cores), and its Settings cold start is 2–4x faster in every cell that has a timing.
sarvadrishti uses ~0.3–0.5 GB more host RAM. The AVD 2-vCPU / 6-core boot (79 s) is still the noisy cell
flagged below.

## What the matched cells show (1 guest vCPU, both engines)

- **Boot:** sarvadrishti is slower at every host-core setting: 70–89 s against 48–63 s for the AVD, roughly
  1.4–1.5× at 2–6 cores.
- **Settings start:** sarvadrishti is often faster at 2–6 cores (1.4–2.1 s against 1.9–3.0 s for the AVD). The
  AVD's 1-core starts were slow (4.6 s median). Three runs per cell is enough for large differences
  only; treat this as a signal.
- **Memory:** both use 4.1–4.4 GB of host RAM. sarvadrishti is about 0.2–0.3 GB higher.

## Failures and what they mean

- **sarvadrishti 1 vCPU on 1 host core: 2 of 3 runs failed.** The guest kernel panicked at about 10 ms with
  *"IO-APIC + timer doesn't work!"*, after printing *"8254 timer not connected to IO-APIC"*. Those
  runs were not slow; they died early.
  **Reliability test (`scripts/panicrate.sh`, 10 boots each):** 1 host core: **0 of 10 booted, 10 panicked**.
  4 host cores: **10 of 10 booted** (74–125 s, median ~77 s). So sarvadrishti needs at least 2 host cores today:
  on 1 core the timer is never delivered during the kernel's boot-time timer check.
  An earlier guess (missing MADT IRQ0→GSI2 override) was **tested and rejected**: adding it made every
  boot panic (20 of 20), because sarvadrishti injects the timer through the legacy path. It was reverted.
- **AVD 4 vCPUs on 1 host core: 2 of 3 runs timed out** at the 500 s limit. Four guest CPUs on one host
  core cannot keep up. This is a real limit of that configuration, not a harness error.
- **Settings timing missing** in the AVD 2-vCPU-at-1-core, AVD 4-vCPU-at-1-core and AVD 4-vCPU-at-2-core
  rows. Those runs booted but the app-start test returned no value. The cause is not established.
- **AVD 2 vCPUs on 1 host core:** boots of 192–268 s, the slowest successful AVD boots in the sweep.

## Anomalies to check before publishing

- **AVD 2 vCPUs boot slower than AVD 4 vCPUs at 6 host cores** (79 s against 47 s). That's the opposite
  of what the core count predicts, so it's probably host noise (background load or thermal state). It
  needs a re-run before anyone relies on it.
- **Single-run spread:** some cells vary by 20–40 s between runs (for example AVD 2 vCPUs at 6 cores:
  78–100 s). Three runs don't pin down the median well.

## Resolved in this report

- The `TIMEOUT` label was wrong for panics. The sweep now reports the real reason (`VM_EXITED`).
- The fair 1-vCPU comparison is the only apples-to-apples result. The 2- and 4-vCPU rows are AVD-only.

## Still open

1. **1-host-core boot: fixed.** Cause: the 1 ms tick thread ran at the same priority as the spinning
   vCPU thread, so on one core it only got the CPU at quantum ends and too few timer ticks reached the
   kernel's `check_timer` window. Fix: tick thread at `THREAD_PRIORITY_TIME_CRITICAL`. Re-test
   (`scripts/panicrate.sh 10 1`): **10/10 booted** (73.8–75.0 s), up from 0/10. The 1-core rows in the
   tables above predate the fix.
2. **Re-run the suspicious AVD cells** (2 vCPUs at 6 cores, and the missing Settings timings).
3. **Multi-vCPU sarvadrishti: implemented (`--vcpus N`).** Verified with `scripts/smpcheck.sh`:

   | vCPUs | Boot | Guest nproc | Guest per-CPU busy in 10 s load (100 = 1 s) | Host sarvadrishti CPU | Settings |
   |---|---|---|---|---|---|
   | 1 | 68.0 s | 1 | 1164 | 100 % | 0.66 s |
   | 2 | 58.2 s | 2 | 1165 / 1164 | 191 % | 1.33 s |
   | 4 | 68.7 s | 4 | 1064 / 1119 / 1161 / 1151 | 351 % | 1.82 s |

   Single runs, unpinned. The extra CPUs do real work (guest and host both show it). 4 vCPUs is not
   faster than 2 to boot: all device exits are served by one thread. The matched 2- and 4-vCPU sweep
   rows are being re-run against the stored AVD baseline.

## Scope

- One laptop, with CPU affinity to simulate core counts. Hyper-threading siblings count as separate
  cores in the sweep, so "6 cores" means 6 logical CPUs.
- Three runs per cell. Good for large differences, not for small ones.
- Both engines were run with SwiftShader and the same guest RAM, disk mode and host limits.

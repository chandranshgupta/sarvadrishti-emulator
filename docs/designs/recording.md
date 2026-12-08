# Recording layer (build step 2)

Status: **built and verified on a real boot, 2026-12-02.** Rule from the product plan: the runtime
always records; the Control Center only displays and exports.

## Decisions

| Question | Decision | Why |
|---|---|---|
| Where runs live | `%LOCALAPPDATA%\sarvadrishti\runs\<run-id>\` (override `--runs-dir`) | Per Windows user, private, works on any PC |
| Run id / trace id | `20261202T183027Z-506c` (UTC time + pid) | Sortable, unique per run, on every event |
| Event format | JSON Lines, `events.jsonl` | Appendable, streamable, one parser for file and channel |
| Live channel | AF_UNIX socket `<run>/live.sock` | No network port; same code on Windows 10 1803+, Linux, macOS; access limited by the folder's user-only permissions |
| Remote viewing | Not built | Needs auth and encryption; would be a separate, off-by-default relay |
| Detail levels | `--record-level normal` (default) or `trace` | Every VM exit is millions per second, so only in `trace` |
| RAM snapshots | On demand only (`dump`). At run end only if the setting or `--carve-at-exit` (strings) / `--ram-dump-at-exit` (raw `.bin`) asks | Lean by default: memory is saved when the user asks |

## Run folder

| File | Contents |
|---|---|
| `run.json` | run id, pid, version, start time, command-line args |
| `events.jsonl` | every event (below) |
| `live.sock` | live channel while the run is active; removed at clean exit |
| `serial.txt` | raw kernel serial console |
| `net.pcap` | every Ethernet frame in and out of the phone (Wireshark) |
| `dns.txt` | unique domains looked up (written at exit) |
| `logcat.txt` | Android log from the virtio-console port. **Empty today:** the guest does not log there (pre-existing gap) |
| `ram-<tag>.bin` | raw guest RAM (`<tag>` = dump number, or `final`) |
| `strings-<tag>.txt` | every string in RAM, one per line: `A` (ASCII) or `U` (UTF-16LE), offset, text (capped at 4096 chars, marked `...`) |
| `dex-<tag>.txt` | DEX file headers found in RAM: offset, size |

## Events

Every line has `run`, `seq`, `t_ms` (since run start), `wall_ms`, `kind`, `name`, `file`,
`line`, `thread`, plus fields. Keys that look like secrets (`token`, `password`, `cookie`, ...) are
written as `***` by the recorder itself.

| kind | When |
|---|---|
| `run_start` / `run_end` | start; end with `status` (`ok` or the error message) |
| `span_start` / `span_end` | each boot stage and RAM dump: `step`, `depth`, `duration_us`, `status` = `ok` / `error` (+`error`) / `abandoned` (left by an early return) |
| `touch` | file reads/writes with target and bytes |
| `log` | every console line of `sarvadrishti boot` (`label : value` becomes `name` + `value`) |
| `serial` | each kernel console line |
| `milestone` | `kernel_started`, `init_started`, `kernel_init_done`, `zygote_seen`, `android_input_driver_ok`, `gpu_renderer_connected` |
| `counters` | every second: exits per kind per second, IRQs, per-vCPU runs/halts, per-disk bytes read/written and flushes, NAT bytes and flows, GPU contexts/submits/errors, host CPU % (100 = one core) and working set |
| `dns` | each domain the phone looks up, live |
| `exit` | every VM exit (`trace` level only) |
| `command`, `channel`, `pong` | live channel activity |
| `crash` | native exception (code, module, offset), written without blocking |

## Live channel protocol

UTF-8 lines. On connect the server sends the whole `events.jsonl` so far, then one marker line
`{"kind":"channel","name":"replay_end"}` (live only, never written to the file), then every new
line. A client that wants only new results (like `sarvadrishti focus`) skips everything up to the marker.
The client may send `ping`, `dump`, and the App Focus commands (`focus`, `focus-apk`, `unfocus`,
`focus-dump`; see `app-focus.md`). A line over 256 bytes, or anything else, closes that client
and logs `rejected_command`. A client that falls 65,536 lines behind is dropped, so the VM never
waits on a viewer.

`sarvadrishti watch [--run ID] [--dump] [--runs-dir D]` is the reference client until the Control Center exists.

## Measured (2026-12-02, Android 13, 3 GB RAM, RTX host GL)

- Boot to `boot_completed`: 41 s with recording (37–40 s before).
- `dump` of 3 GB: the phone pauses only for `ram.snapshot` (2.6 s, raw `.bin`). `ram.extract`
  (strings + DEX, 8.2 M ASCII + 282 k UTF-16, 351 MB) runs 20 s on a background thread, reading the
  memory-mapped `.bin`. 0 ANRs afterwards.
- Host CPU while idle on the launcher: about 9% of one core.

## Disk cap

Before each new run, sarvadrishti deletes the **oldest finished** runs until the runs folder is under
`--runs-max-gb` (from settings, default 2; `0` = never delete). A running phone (`live.sock` present) and the new
run are never deleted; only folders that contain `run.json` are touched. Every scan and every
deletion is an event (`cleanup` `runs_scan` / `run_deleted`). Measured before the cap existed:
the 2026-12-02 test runs wrote 3 to 7 GB each under `%LOCALAPPDATA%\sarvadrishti\runs` on C:.

## Shutdown time

End-of-run strings are extracted straight from the stopped VM's memory: shutdown went from 91 s to
20 s (2026-12-02). `--ram-dump-at-exit` writes the 3 GB `.bin` as well and costs about a minute.

## Known limits

- **First version froze the phone ~15 s per dump** (strings extracted from live RAM on the VM loop),
  and Android reported SystemUI and 8 other apps as not responding. Fixed the same day: snapshot
  first, extract in the background. `--no-ram-dump` still writes the `.bin` temporarily and deletes
  it after extraction.
- **Disk use:** each run's final dump writes RAM size + strings (about 3.4 GB at 3 GB RAM). No
  automatic clean-up yet; `--no-ram-dump` keeps only the strings.
- **Dumps contain everything in the phone's memory,** including anything typed into it. Run folders
  are private to the Windows user; treat them as sensitive.
- `logcat.txt` stays empty (see above).
- With more than one vCPU, an on-demand dump is taken while the other vCPUs keep running, so it
  is not a perfectly consistent snapshot. The final dump is taken after all vCPUs stop.

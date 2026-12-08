# App Focus (runtime side)

Status: **built and verified on a real phone, 2026-12-02.** Pick one Android app; the runtime blocks
other apps' network, attributes the focused app's connections, records its CPU/memory, and can dump
only its memory. The Control Center sends the commands and displays the events; the work happens in
the runtime (`crates/sarvadrishti-cli/src/focus.rs`).

## Commands

Over the live channel (`<run>/live.sock`, see `recording.md`), or from the CLI:

| Channel line | CLI | Effect |
|---|---|---|
| `focus <package>` | `sarvadrishti focus <package>` | Focus on an installed app |
| `focus-apk <path>` | `sarvadrishti focus --apk <path>` | `adb install -r`, then focus on the newest-updated package |
| `unfocus` | `sarvadrishti focus --off` | End focus, write `net-<package>.pcap` |
| `focus-dump` | `sarvadrishti focus --dump` | Dump the focused app's memory |

`sarvadrishti boot --focus <package>` / `--focus-apk <path>` focus once Android has booted.
The CLI waits for the command's result and exits non-zero if it failed.

Validation: package names are `[A-Za-z0-9._]` with at least one dot; a channel line over 256 bytes or
any other command closes that client.

## What focus does

1. **Waits for Android to settle** (uptime ≥ 90 s). Heavy work during the first minute after boot
   starved `system_server` and caused "System UI isn't responding" (measured 2026-12-02).
2. **Firewall in the phone** (needs root; the worker runs `adb root` itself):
   - `sarvadrishti_focus` filter chain: the focused app's uid is allowed, every other app uid (10000–19999)
     is rejected. System uids (DNS resolver, netd) keep working. IPv4 and IPv6.
   - `sarvadrishti_mark` mangle chain: packets from the focused uid get DSCP 41 (IP TOS 0xA4).
   - System apps (uid < 10000, e.g. Settings) are observed only, with no firewall.
3. `am kill-all` (background cached apps), launch the app, `renice -10` its processes.
4. **Per-app network attribution from the pcap, no polling:** the runtime sees every guest frame, so
   a marked frame identifies the flow; replies are matched by flow. Short-lived connections are
   caught (polling `/proc/net` missed them).
5. Every 3 s: process list (rescanned every 15 s), CPU %, RSS.

Turning focus off removes both chains (also duplicates), writes `net-<package>.pcap` (marked flows
and their replies only, Wireshark-readable), and ends. When the phone shuts down while focused, the
pcap is still written.

**Limits:** DNS lookups are made by the system resolver, so they are not attributed to the app (they
stay in `net.pcap` and `dns` events). IPv6 traffic is blocked for other apps but not marked or
attributed (sarvadrishti's NAT is IPv4).

## Events

All on the live channel and in `events.jsonl`, with the common fields from `recording.md`.

| kind / name | Fields |
|---|---|
| `span_start` / `span_end` `focus.start` | `package`, `uid`, `prioritized_pids`, `duration_us`, `status` |
| `focus` `waiting_for_android_to_settle` | `uptime_s` |
| `focus` `firewall_on` / `firewall_off` | `allowed_uid` |
| `focus` `adb_root`, `system_app_no_firewall`, `not_active`, `dump_without_focus` | |
| `focus_conn` `flow` | `proto` (`tcp`/`udp`), `local_port`, `remote` (`ip:port`), once per new flow |
| `focus_stats` `app` | `package`, `pids`, `rss_kb`, `connections` (flows seen), `cpu_pct` (after the first sample) |
| `span_end` `focus.stop` | `package`, `guest_up`, `connections`, `focused_ms`, `pcap_packets`, `pcap_total_packets` |
| `span_end` `focus.app_dump` | `package`, `pid`, `regions_dumped`, `bytes`, `strings`, `skipped_<reason>` counts |
| `span_end` `focus.install_apk` | `package` |
| `error` `firewall_on`, `firewall_off`, `focus_sample`, `focus_launch`, `focus_apk`, … | `error` |

`focus_stats` changed on 2026-12-02: the field `sockets` is now `connections`.

## Memory dump of the focused app

`focus-dump` reads the main process's memory through `/proc/<pid>/mem` and writes, in the run folder:

- `appmem-<package>-<n>/` — one `<start>-<end>.bin` per region, plus `maps.txt`
- `appstrings-<package>-<n>.txt` — every ASCII (`A`) and UTF-16LE (`U`) string, tab-separated with its
  real **virtual address** and text

Dumped: heap (`[anon:dalvik-*]`), stack, anonymous, ashmem and `/data/...` mappings. Skipped and
counted (`skipped_<reason>`): shared OS files (`/system`, `/apex`, `/vendor`, ...), device mappings,
unreadable regions, kernel pages, regions over 512 MB, and anything past a 2 GB total. Measured on
YouTube: 625 regions, 469 MB, 97,000 strings, 31 s. The phone keeps running.

## Measured (2026-12-02)

- Firewall: the focused uid's connection succeeded, the same connection from another app uid was
  refused; both attributed/blocked as expected.
- Attribution: 24 flows recorded for a YouTube session, including two test connections made as that
  uid; `net-<package>.pcap` held 68 of 184 packets.
- Health after a focus run: 0 "not responding" reports, 0 crashes, all firewall chains removed.

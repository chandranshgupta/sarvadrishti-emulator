# Isolation and the decoy phone

Status (2026-12-12): **built and verified on a real phone**, except where marked. One laptop only.

| Layer | State |
|---|---|
| Block private ranges (all modes) | Built, unit-tested |
| Everyday / Analysis modes, locked while running | Built; mode choice in Control Center |
| Controlled internet (rate limit, byte cap, `connections.tsv`) | Built, unit-tested; not run against the real internet yet |
| Job object around the emulator | Built, tested (limits set, kill-on-close). **Not** a full sandbox: no low-rights token, no file or network restriction on the process itself |
| Throwaway disk | Built (copy-on-write, discarded at exit), seen in a real boot |
| Decoy phone | Built; real phone result: 6/6 contacts, 6/6 SMS, 9/9 bait files. Call log shows 10 where 8 were added (the image already had entries, not investigated) |
| Exfiltration detector | Built; found a canary in the packet capture end to end |
| File diff | Built; correct created, changed and deleted lists end to end |
| Social app logins | Bait `session.json` files only. No real or fake sign-in exists |
| Fuzzing, device review, independent audit | **Not done** |

Measured findings: 1 CPU / 2 GB with software graphics gave "System UI isn't responding" (load average
25, 3 ANRs); 2 CPUs / 3 GB gave none, so Analysis mode now uses at least that. The Android SMS
provider silently drops inserts from anything but the default messaging app, so messages are written
to the telephony database directly. Everyday mode at 1 CPU / 2 GB with the host graphics card
reached the home screen in about 27 s with no ANR.

## Goal

Let an analyst run hostile apps and see everything they do, with as little chance as possible that
anything reaches the host, the home network or real accounts. No emulator can promise "nothing gets
out", so the design is layers: each layer assumes the one before it has a bug.

Two modes, chosen in the Control Center and stored in settings:

| | Everyday | Analysis |
|---|---|---|
| Network | Internet through the host; private and link-local ranges always blocked | Offline by default; optional controlled internet |
| Graphics | Host graphics card | Software rendering only |
| Host process | Normal | Job object, low-rights token, no child programs, memory cap |
| Phone disk | Persistent | Throwaway overlay, reset after each run |
| Phone contents | Empty, as today | Decoy persona (below) |
| Changing mode | Any time the phone is stopped | Locked while a run is active |

## Known gaps today (checked in the code, 2026-12-12)

1. Default `nat` mode blocks only loopback, the gateway, broadcast and multicast
   (`destination_allowed` in `crates/sarvadrishti-virtio/src/nat.rs`). The guest can reach 192.168.x.x,
   10.x.x.x and 169.254.x.x on the user's network.
2. `--net sinkhole` opens no host sockets: DNS answers a dummy address and every TCP connection gets a
   reset, including raw IP addresses. This is sound for the network.
3. The graphics library is Google's and parses guest data on the host with the user's rights.
4. adb, the serial console and vsock are not audited.

## Layer 1: network

- **Block private ranges in every mode:** RFC 1918 (10/8, 172.16/12, 192.168/16), link-local
  169.254/16 (cloud metadata lives here), CGNAT 100.64/10, plus the existing loopback, gateway,
  broadcast and multicast rules. Tested with a real listener on a LAN address that the guest must fail
  to reach. IPv6 handling to be checked: UNVERIFIED whether the guest has IPv6 at all.
- **Analysis, offline (default):** the existing sinkhole. Every DNS query and connection attempt is
  recorded.
- **Analysis, controlled internet:** needed because many apps work only online. Host NAT with: private
  ranges blocked, a per-run log of every connection, a connection and byte rate limit, and an optional
  allow-list of domains. The user switches it on per run and the run record states that it was on.
- A banner in the Control Center says which network mode the phone is in.

## Layer 2: the host process

- Run the emulator inside a Windows job object (no child processes, memory limit, killed when the
  Control Center closes) and a restricted, low-integrity token, so a bug in a virtual device or the
  graphics library lands in a small box.
- Analysis mode uses software rendering only, so the host graphics library never sees guest data.
- UNVERIFIED: whether the Google emulator DLLs load under a low-integrity token. Must be tested.

## Layer 3: disposable state

Analysis runs start from a copy-on-write overlay of a clean phone. When the run ends the overlay is
kept for inspection and then discarded. The base disk is never written in this mode.

## Layer 4: the decoy phone (Analysis mode)

A phone that looks lived in, so apps that check for an empty device behave as they would on a real one,
and so stolen data can be recognised. **All of it is generated, labelled as decoy in the run record and
never shown as real. Nothing is copied from the user's real data.**

Contents, generated per run from a seed stored in the run record:

- **Contacts, call log and SMS.** Plausible names, numbers from reserved fictional ranges, a realistic
  spread of dates. Method: as root, insert through Android's content providers, or write the provider
  databases; incoming SMS can also arrive through the modem the VMM already emulates
  (`at_modem.rs`). UNVERIFIED which method works on this Android 13 image.
- **Signed-in social apps.** A fake account cannot honestly sign in to a real service, so the plan is
  two honest levels. Level 1: plant account entries and session-looking tokens on the phone, so an app
  or malware that reads them sees a signed-in device; the apps validate nothing because the network is
  off. Level 2 (user's choice): the user supplies a burner account they own and signs in once with
  controlled internet; the phone then keeps that session. We never create accounts on real services.
  Apps that check the login online will not pass at level 1. That is a stated limit.
- **Bait files with sensitive names**, such as `passwords.txt`, `bank-statement-2026.pdf`,
  `seed-phrase.txt`, `tax-return.pdf`, `id-scan.jpg`, in the places malware searches (Downloads,
  Documents, DCIM, app folders). Each contains a unique canary: a unique decoy string, and where a file
  type allows it a canary URL on a host the user controls.

## Layer 5: observation

Each of these is recorded outside the guest, where the app cannot see or change it:

- **Exfiltration detector.** After the run, search the pcap, the DNS log and the RAM strings for every
  decoy value and canary ID. A hit says which bait left, to where and when. Because it reads host-side
  captures, it works even if the app encrypts nothing at the guest.
- **File access.** Diff the overlay against the clean image after the run (host side), listing created,
  changed and deleted files. Live file-access events need a guest component: UNVERIFIED.
- **Contact, SMS and call-log reads.** Content-provider access through logcat and the existing
  App Focus attribution. UNVERIFIED how much Android 13 logs.
- **Canary hits from the internet.** If the user hosts the canary listener, hits show up there; in
  offline mode the DNS lookup of the canary domain is itself the signal.

## Layer 6: proof

- Test: a listener on a private address must be unreachable from the guest in every mode.
- Test: job object limits hold (a child process cannot start, memory cap kills).
- Fuzz the virtio devices and review adb, console and vsock.
- Public wording stays "reviewed by us, not independently audited" until someone else audits it.

## Build order

1. Block private ranges (smallest change, closes a real hole), with tests.
2. Everyday and Analysis modes in settings and the Control Center; analysis defaults to offline and
   software rendering; mode locked during a run.
3. Job object and low-rights token; throwaway overlay.
4. Decoy persona: contacts, call log, SMS, bait files, planted accounts.
5. Exfiltration detector and file diff in the recording.
6. Controlled internet with filter, rate limit and log.
7. Fuzzing and device review.

## What this does not cover

- Escapes through a hypervisor (Windows) or CPU bug.
- Apps that detect the decoy or the emulator by other means; the anti-evasion notes in the README apply.
- Malware that needs a real signed-in account to behave.

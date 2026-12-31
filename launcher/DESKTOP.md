# Linux desktop sessions on a 1 GiB handheld

## Host contract

Any `kind = "app"` package may opt into Gizlet OS's Linux desktop session host layer by declaring `desktop_session` in `gizlet.toml` and `manifest.json`:

- `desktop_session = "guarded"` — root-owned cgroup v2 scope (`gizlet-desktop-<id>.scope`), workload OOM isolation (`work-<pid>`), compositor watchdog with a 2-second teardown grace window, `/run/gizlet/desktop-pressure` OSD warnings, and a filtered `/run/gizlet/desktop-media` mount worker. May also be chosen as a profile's home-screen launcher (with `apps.read` / `apps.launch`), handing off cleanly to other apps via `GIZLET_HOST_SOCK` and falling back to the built-in Launcher with a host recovery toast on failure.
- `desktop_session = "container"` — superset of `"guarded"` that also provisions a pre-mapped 65536 sub-UID user namespace (`GIZLET_DESKTOP_USERNS_FD`) and preserves subordinate ownership inside `overlay/` during boot repairs (persisted in root-owned `device/settings/desktop-containers` across uninstall and reboot). Requires `rootfs` and cannot run in launcher mode. Any retained container desktop package that lacks `desktop_session` in its manifest is refused fail-closed until updated to declare `desktop_session = "container"`.

The host owns the FN listener, the overlay, app supervision and the Launcher. Desktop sessions have no background audio handoff and no unguarded fallback. Their broker refuses nested `gizlet run` requests that would start another foreground app with a separate scope and FN owner (custom desktop launchers start other apps through `apps.launch` handoff instead). Ordinary apps without `desktop_session` keep the usual optional `gizlet-app-<id>.scope`.

1. The supervisor requires the existing CLI `--drop-privileges` command, the matching app ID and an ordinary app UID. It refuses a previous scope, missing controllers, unreadable kernel data or insufficient headroom.
2. A transient root-owned systemd scope (`gizlet-desktop-<id>.scope`) starts with a short-lived `sleep` process. The supervisor verifies that process's exact unified membership and reads the kernel limits on the scope and its parent. The scope is delegated to the root supervisor. No cgroup permissions or control descriptors are passed to the app.
3. The supervisor moves the temporary process to `desktop`, enables the memory and PID controllers below the empty parent and verifies support for workload grouping, `cgroup.kill`, the freezer and process tracking. A pre-exec hook moves the CLI child by writing `0` to the leaf's `cgroup.procs` and checks `/proc/self/cgroup` before executing the normal privilege drop. The temporary process ends as soon as the child has started.
4. The non-root native entry inherits `GIZLET_DESKTOP_GUARD=1`, `GIZLET_DESKTOP_CGROUP=/sys/fs/cgroup/system.slice/gizlet-desktop-<id>.scope`, `GIZLET_DESKTOP_PRESSURE=/run/gizlet/desktop-pressure` and `GIZLET_DESKTOP_MEDIA=/run/gizlet/desktop-media`. Its unified membership is `0::/system.slice/gizlet-desktop-<id>.scope/desktop`. It should verify both membership and limits before starting its compositor or payload. Monitor compositor startup and exit from the native entry too. The host waits for two consecutive samples before tracking a display PID because a fork briefly inherits its parent's name.

Use the **scope** for the panel ratio `memory.current / memory.max`, the warning threshold `memory.high`, `memory.swap.current`, `memory.swap.max`, `pids.current`, `pids.max` and `memory.events`. A root-owned, readable file at `GIZLET_DESKTOP_PRESSURE` (`/run/gizlet/desktop-pressure`) holds `normal`, `high`, `reclaimed` or `exiting`. Reopen the path for each read because updates are atomic renames. The host overlay can show warnings even when the desktop panel has stopped. FN supersedes a warning without waiting for a client reply. The legacy path handles FN directly when the system UI cannot draw the menu.

## Container accounts and storage

For `desktop_session = "container"` only, the privileged drop wrapper prepares a user namespace using a short-lived child with the ordinary app credentials. The only inherited namespace descriptor, `GIZLET_DESKTOP_USERNS_FD`, refers to that new namespace. The native controller and compositor stay outside it. The container client joins it, confirms both maps and enters its own mount and PID namespaces. Guest login UID and GID 1000 map to the app. Other guest IDs 0 through 65535 map to the dedicated host range starting at 1048576. The SquashFS owner table uses this offset. Package managers such as APT can switch to `_apt` with normal signature checks. Boot repairs preserve only delegated IDs inside the app's `overlay/` directory.

The session uses the per-profile `.home` below its save folder. The host provides a filtered media view at `GIZLET_DESKTOP_MEDIA` (`/run/gizlet/desktop-media`) for a recursive slave bind to `/media`, with the app's own writable shared folder bound separately. See [the Launcher permissions](README.md#permissions) and [Desktop storage](README.md#desktop-storage).

## Starting budgets and policy

These values are conservative starting points for measurement on each board. The supervisor leaves swap configuration untouched.

| Resource | Policy |
| --- | --- |
| Host headroom | Reserve 128 MiB from `MemAvailable` sampled before launch, plus the whole swap allowance to account for incompressible zram. Recheck for at least 96 MiB of headroom after setup. |
| Session swap | The lesser of 64 MiB, `SwapTotal`, and `(MemAvailable - 128 MiB - 384 MiB)` rounded down to whole MiB, so tight 1 GiB / ~700 MiB boards with zram still retain the minimum 384 MiB budget. A system with no swap still needs the kernel's `memory.swap.max` interface. |
| Session memory | Cap the remaining whole MiB at 750. Reject a budget below 384 MiB. Set `memory.high` to 80% of the cap, rounded down to whole MiB, at most 600 MiB. |
| Session tasks | `pids.max=384`, including threads. |
| Desktop | `memory.low=128 MiB` for relative reclaim protection. The session and desktop both keep `memory.oom.group=0`. |
| Workload | Each group has `memory.oom.group=1`, `pids.max=288`, `memory.max` 128 MiB below the session cap, and `memory.high` at least 32 MiB below its own cap and at most the session high mark. The host tries to raise its members' OOM scores to at least 700. |

Every 200 ms the host checks the scope, kernel events, available memory, display processes and workload membership. The desktop and all descendants count against the shared cap from birth. Classification is best effort. Known browsers and terminals, applications launched from panels, file managers or D-Bus, and other large programs move to `work-<host-pid>` with their observed children. Later descendants inherit the leaf, including subprocesses using `setsid`. A child can opt into grouping before exec by setting its process name to `gzl-work` and waiting for `/work-<number>` membership with a bounded timeout. The host accepts no PID or group path from that child. Process names direct reclamation only and confer no rights.

The source leaf is briefly frozen for migration and membership and start time are rechecked. A slow freeze is retried on the next sample. Linux leaves earlier page charges in the old cgroup, so the watchdog ranks groups by the larger of current charges and summed resident memory. Shared pages can make RSS overestimate a group's size. Unknown or short-lived jobs that avoid classification are still covered by the parent limits and final cleanup.

The supervisor warns on high usage, new high/max/OOM events, or less than 96 MiB of system headroom. After two seconds of continuous pressure it kills the largest populated workload of at least 16 MiB, then allows time for recovery. Below 64 MiB free the first interval shortens to 400 ms. Near the hard cap or with inadequate host headroom and no suitable victim, the host ends the desktop. Continued pressure is bounded to eight seconds, or two under emergency conditions, even if more workloads appear. The kernel may reclaim a workload sooner on a burst.

## Recovery

FN → Quit, supervisor termination, native entry exit, sustained loss of a tracked display component (`weston`, `Xwayland`, `labwc`, `sway`, `xfwm4`, etc., persisting past the 2-second teardown grace window), lost protection and unrecoverable pressure all converge on the same cleanup. The 2-second grace window prevents clean logout or fast startup error teardown from being misclassified as a critical display crash. The root supervisor sends `SIGTERM` and `SIGCONT` through validated pidfds to the scope's leaves. After one three-second deadline it writes to the original scope's `cgroup.kill`, including detached sessions and late forks. The supervisor waits for its child and verifies `populated 0` or removal of that cgroup. On errors an emergency guard attempts the same hierarchy kill. A process stuck in uninterruptible kernel I/O can delay release. A failed drain is reported, and another launch of the same app is refused while the old scope exists.

The boot session checks the recorded root supervisor PID, cgroup inode and unit name in `/run/gizlet/desktop-owner` after reaping the CLI, so it can clean up a killed supervisor without targeting a replacement unit. A root-only notice (`/run/gizlet-desktop-notice.json`) is consumed once by the built-in Launcher. On automatic recovery the system UI releases its overlay and focus, even when the menu was open. Process exit releases DRM, audio and namespace references. The CLI drops the uinput and other brokers and the session mount guards. No recovery step deletes the home directory, saved files or writable container layers. Forced exit can lose unsaved edits.

## Tests

From the repository root use the existing Launcher Cargo tests or run the standalone policy tests on a development host. Put binaries and target directories in a scratch directory.

```sh
rustc --edition=2021 --test launcher/crates/session/src/supervise/desktop_policy.rs -o "$SCRATCH/desktop-policy"
"$SCRATCH/desktop-policy"
CARGO_TARGET_DIR="$SCRATCH/target" cargo test --locked --manifest-path launcher/Cargo.toml --workspace \
    -- desktop pressure_banner supervise::tests:: handoff::tests:: --test-threads=1
```

The RK3326 `release_tests` suite includes `:desktop_guard_test`. The standalone [QEMU test](../devops/bazel/soc/tests/desktop_guard_test.py) needs the card-test runner's `qemu-system-aarch64`, `mcopy`, `mksquashfs` and Python 3. Use a fresh, uncompressed CI card image with the new Launcher. Give the kernel filename on its boot partition. The test expands a sparse copy to 16 GiB for normal first-boot provisioning. Each guest uses a disposable snapshot, has no network interface, and installs the [test entry](../devops/bazel/soc/tests/desktop_guard_fixture.sh) only in that snapshot.

```sh
TMPDIR="$SCRATCH" python3 devops/bazel/soc/tests/desktop_guard_test.py "$IMAGE" "$KERNEL_NAME"
```

The 512 MiB guest must refuse before reaching the entry. The 1 GiB guest checks real UID and membership, read-only limits, a deliberately colliding scope, an independent session ignoring TERM with its own child, a simulated hung display exit (`Critical`), fast display teardown races (`Failed` / `Closed`), guarded desktop launcher mode (`desktop_session = "guarded"` without `userns` FD), mount cleanup, a surviving system UI and relaunch with persisted data. It then updates the fixture with a hosted asset pack and binds one TF1 file. The ordinary app checks the combined read-only view, the asset environment paths, saved files and the absence of raw media and temporary mounts. These checks do not exercise physical FN, accelerated graphics or a full desktop environment.

## Handheld acceptance

Use a QA profile with saved work and an observer outside the desktop. Test both a no-swap image and one already configured with 512 MiB logical zram. The tools below do not configure swap or change the host. Build the [bounded workload](tests/desktop-pressure.c) for the target and make it available in the desktop's private home through a normal file transfer. Run the [read-only observer](tests/desktop-observe.sh) on the host before each launch, passing the desktop app ID. It samples up to 300 times at 200 ms intervals and writes to standard output.

```sh
zig cc -target aarch64-linux-musl -static -Os -Wall -Wextra -Werror \
    launcher/tests/desktop-pressure.c -o "$SCRATCH/desktop-pressure"
sh launcher/tests/desktop-observe.sh dev.example.desktop
```

From a **non-root desktop terminal**, run one copy of `./desktop-pressure high` or `./desktop-pressure stuck`. Each invocation reads `GIZLET_DESKTOP_CGROUP`, checks its own workload membership, the cgroup v2 filesystem and real session limits before allocating. Two processes together attempt at most 608 MiB over at most 29 seconds. The test charges the entire session against the smaller workload budget and stops growing at least 8 MiB below that budget. The host verifies the actual child limits, which are private under a strict umask. `high` targets the high watermark plus 8 MiB, subject to these safety stops. `stuck` aims for 95% of the high mark and creates a separate, TERM-ignoring session. If a safety stop is reached first, record the test as inconclusive. The probe deliberately avoids forcing a global OOM or modifying controller values.

| Scenario | Check |
| --- | --- |
| Normal use | Open file manager, terminal and browser, play audio and test keyboard, gamepad and mouse. Exercise Continue and normal logout. |
| Sustained load | Run `high` and compare pressure tokens, event deltas and the reclaimed `work-*` path in the session log. The desktop and other windows should survive when reclaim succeeds. Check the kernel log for any global OOM. |
| Worst-case FN | Run `stuck`, then use the physical FN menu while work is active, including when the desktop is unresponsive. Confirm no independent child or input grab survives. Also test a card with no overlay. |
| Unattended failure | Use a QA build with a bounded compositor exit or a workload that remains at high pressure after reclaim. Check the one-shot Launcher explanation and no automatic restart loop. |
| Repeatability | Run ten launch, load, exit and relaunch cycles per swap configuration. Compare a saved file and writable overlay before and after. Open another app and confirm input, sound and display focus. |

Record board, OS and app versions, GPU renderer, services, limits, `MemAvailable` minimum, memory and swap peaks, zram physical bytes, `memory.events` deltas, kernel OOM lines, selected workload, and before/after process, audio, DRM, virtual device and mount inventories. Record video or monotonic timestamps. Target at most one second from FN press to a usable menu and eight seconds from confirmation to working Launcher D-pad navigation, including the three-second grace interval. On a legacy system time from the direct FN exit. Retain the slowest run. Any global OOM, failed FN, killed host service, unusable Launcher or required reboot fails acceptance.

#!/bin/sh
# Read-only. Run on the host before opening a desktop session. Maximum 300 samples.
# Usage: sh launcher/tests/desktop-observe.sh <app-id>
set -eu
app_id="${1:?usage: desktop-observe.sh <app-id>}"
scope="/sys/fs/cgroup/system.slice/gizlet-desktop-${app_id}.scope"
printf '%s\n' 'uptime_s available_KiB current_B high_B max_B swap_B swap_limit_B tasks high_events max_events oom oom_kill zram_phys_B pressure'
for _ in $(seq 300); do
    read -r seconds _ < /proc/uptime
    available=$(awk '$1 == "MemAvailable:" { print $2 }' /proc/meminfo)
    if [ ! -r "$scope/memory.current" ]; then
        echo "$seconds $available - - - - - - - - - - - absent"
    else
        # The scope may disappear between any two reads during shutdown.
        (
            set -e
            read -r used < "$scope/memory.current"
            read -r high < "$scope/memory.high"
            read -r max < "$scope/memory.max"
            read -r swap < "$scope/memory.swap.current"
            read -r swap_limit < "$scope/memory.swap.max"
            read -r tasks < "$scope/pids.current"
            events=$(awk '{a[$1]=$2} END {print a["high"],a["max"],a["oom"],a["oom_kill"]}' "$scope/memory.events")
            zram=0
            if [ -r /sys/block/zram0/mm_stat ]; then
                read -r _ _ zram _ < /sys/block/zram0/mm_stat
            fi
            state=$(cat /run/gizlet/desktop-pressure)
            echo "$seconds $available $used $high $max $swap $swap_limit $tasks $events $zram $state"
        ) 2>/dev/null || echo "$seconds $available - - - - - - - - - - - changed"
    fi
    sleep 0.2
done

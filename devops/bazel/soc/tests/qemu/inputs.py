"""Virtual input devices: gizlet-inputd's gamepad and the broker apps create theirs through."""


from .guest import expect_lines, send


def check_inputd(console):
    """Verifies gizlet-inputd end-to-end against the Linux kernel: active systemd service with
    GIZLET_RUNNING_LAUNCHER tracking, root-only IPC socket and runtime udev rule, hotplug capture
    and 0600 hardening of a synthetic physical gamepad, canonical Xbox 360 virtual gamepad creation
    (gizlet-vpad/slot0, 0660 root:input), live BTN_SOUTH forwarding, CLI status, and clean unplug."""
    expect_lines(
        console,
        "for i in $(seq 30); do systemctl -q is-active gizlet-inputd.service && [ -S /run/gizlet/inputd.sock ] && break; sleep 1; done; "
        "systemctl is-active gizlet-inputd.service; "
        "stat -c '%a' /run/gizlet/inputd.sock; "
        "test -f /run/udev/rules.d/85-gizlet-inputd.rules && echo udev-rule-ok; "
        "tr '\\0' '\\n' < /proc/$(systemctl show -P MainPID gizlet-inputd.service)/environ | grep -c '^GIZLET_RUNNING_LAUNCHER=.'",
        b"active",
        b"600",
        b"udev-rule-ok",
        b"1",
    )
    script = (
        b'use strict;\n'
        b'use warnings;\n'
        b'use Fcntl qw(O_RDONLY O_RDWR O_NONBLOCK);\n'
        b'sub slurp { open(my $f, "<", $_[0]) or return ""; local $/; my $v = <$f>; close($f); $v =~ s/\\s+$//; $v }\n'
        b'sysopen(my $u, "/dev/uinput", O_RDWR | O_NONBLOCK) or die "open /dev/uinput: $!\\n";\n'
        b'my $UI_DEV_CREATE  = 0x5501;\n'
        b'my $UI_DEV_DESTROY = 0x5502;\n'
        b'my $UI_DEV_SETUP   = 0x405c5503;\n'
        b'my $UI_SET_EVBIT   = 0x40045564;\n'
        b'my $UI_SET_KEYBIT  = 0x40045565;\n'
        b'ioctl($u, $UI_SET_EVBIT, 1) or die "UI_SET_EVBIT: $!\\n";\n'
        b'for my $btn (0x130, 0x131, 0x133, 0x134, 0x13a) { ioctl($u, $UI_SET_KEYBIT, $btn) or die "UI_SET_KEYBIT $btn: $!\\n"; }\n'
        b'my $setup = pack("SSSSa80L<", 0x0003, 0x1234, 0x5678, 0x0100, "Test Raw Gamepad", 0);\n'
        b'ioctl($u, $UI_DEV_SETUP, $setup) or die "UI_DEV_SETUP: $!\\n";\n'
        b'ioctl($u, $UI_DEV_CREATE, 0) or die "UI_DEV_CREATE: $!\\n";\n'
        b'my ($phys_ev, $vpad_ev);\n'
        b'for (1..160) {\n'
        b'    for my $nf (glob("/sys/class/input/event*/device/name")) {\n'
        b'        my $ev = ($nf =~ m{/sys/class/input/(event\\d+)/}) ? $1 : next;\n'
        b'        my $nm = slurp($nf);\n'
        b'        my $ph = slurp("/sys/class/input/$ev/device/phys");\n'
        b'        $phys_ev = $ev if $nm eq "Test Raw Gamepad";\n'
        b'        $vpad_ev = $ev if $ph eq "gizlet-vpad/slot0" && $nm eq "Microsoft X-Box 360 pad";\n'
        b'    }\n'
        b'    if (defined $phys_ev && defined $vpad_ev) {\n'
        b'        my @pst = stat("/dev/input/$phys_ev");\n'
        b'        my @vst = stat("/dev/input/$vpad_ev");\n'
        b'        last if @pst && @vst && ($pst[2] & 0777) == 0600 && ($vst[2] & 0777) == 0660;\n'
        b'    }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "inputd did not create vpad/harden phys ($phys_ev / $vpad_ev)\\n" unless defined $phys_ev && defined $vpad_ev;\n'
        b'my @pst = stat("/dev/input/$phys_ev");\n'
        b'my @vst = stat("/dev/input/$vpad_ev");\n'
        b'die sprintf("phys perms %o", $pst[2] & 0777) unless ($pst[2] & 0777) == 0600 && $pst[4] == 0 && $pst[5] == 0;\n'
        b'my $input_gid = getgrnam("input");\n'
        b'die sprintf("vpad perms %o gid %d", $vst[2] & 0777, $vst[5]) unless ($vst[2] & 0777) == 0660 && $vst[4] == 0 && $vst[5] == $input_gid;\n'
        b'print "inputd-perms-ok\\n";\n'
        b'sysopen(my $vfd, "/dev/input/$vpad_ev", O_RDONLY | O_NONBLOCK) or die "open vpad: $!\\n";\n'
        b'my $drain = ""; while (sysread($vfd, $drain, 240)) {}\n'
        b'# Send back-to-back press + SYN_REPORT + release + SYN_REPORT in one write (tests SYN framing),\n'
        b'# plus physical BTN_NORTH (0x133) and BTN_WEST (0x134) to verify canonical Linux xpad X/Y wire order\n'
        b'# on gizlet-vpad (physical North -> BTN_WEST 0x134, physical West -> BTN_NORTH 0x133).\n'
        b'my $ev_tap = pack("q<q<S<S<l<", 0, 0, 1, 0x130, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x130, 0) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x133, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x133, 0) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x134, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0)\n'
        b'           . pack("q<q<S<S<l<", 0, 0, 1, 0x134, 0) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0);\n'
        b'syswrite($u, $ev_tap) == 288 or die "write tap: $!\\n";\n'
        b'my ($saw_down, $saw_up, $saw_xpad_y, $saw_xpad_x) = (0, 0, 0, 0);\n'
        b'my @seq;\n'
        b'for (1..60) {\n'
        b'    my $buf = "";\n'
        b'    while (my $n = sysread($vfd, $buf, 24)) {\n'
        b'        last if $n != 24;\n'
        b'        my ($s, $us, $ty, $cd, $vl) = unpack("q<q<S<S<l<", $buf);\n'
        b'        $saw_down = 1 if $ty == 1 && $cd == 0x130 && $vl == 1;\n'
        b'        $saw_up   = 1 if $ty == 1 && $cd == 0x130 && $vl == 0;\n'
        b'        push @seq, $cd if $ty == 1 && $vl == 1 && ($cd == 0x133 || $cd == 0x134);\n'
        b'    }\n'
        b'    last if $saw_down && $saw_up && @seq >= 2;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'($saw_xpad_y, $saw_xpad_x) = (@seq >= 2 && $seq[0] == 0x134 && $seq[1] == 0x133) ? (1, 1) : (0, 0);\n'
        b'die "vpad did not forward expected taps ($saw_down,$saw_up,@seq)\\n" unless $saw_down && $saw_up && $saw_xpad_y && $saw_xpad_x;\n'
        b'print "inputd-forward-ok\\n";\n'
        b'my $st = `gizlet inputd status --json`;\n'
        b'die "bad status json: $st\\n" unless $st =~ /Test Raw Gamepad/ && $st =~ /"active_slots":\\s*\\[\\s*0\\s*\\]/;\n'
        b'# Verify one-shot IPC reload actually executes even when client closes immediately.\n'
        b'system("mkdir -p /data/device/settings && printf \'{\\"version\\":1,\\"dpad_as_left_stick\\":true}\' > /data/device/settings/input-devices.json") == 0 or die;\n'
        b'system("gizlet inputd reload") == 0 or die "one-shot reload failed\\n";\n'
        b'my $reloaded = 0;\n'
        b'for (1..40) {\n'
        b'    my $s2 = `gizlet inputd status --json`;\n'
        b'    if ($s2 =~ /"dpad_as_left_stick":\\s*true/) { $reloaded = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'system("rm -f /data/device/settings/input-devices.json && gizlet inputd reload");\n'
        b'die "one-shot reload command was not processed by inputd\\n" unless $reloaded;\n'
        b'print "inputd-status-ok\\n";\n'
        b'close($vfd);\n'
        b'# Hold BTN_SELECT and restart gizlet-inputd to verify EVIOCGKEY seeding (boot-escape).\n'
        b'my $sel_down = pack("q<q<S<S<l<", 0, 0, 1, 0x13a, 1) . pack("q<q<S<S<l<", 0, 0, 0, 0, 0);\n'
        b'syswrite($u, $sel_down) == 48 or die "write select down: $!\\n";\n'
        b'system("systemctl restart gizlet-inputd.service") == 0 or die "restart inputd failed\\n";\n'
        b'$vpad_ev = undef;\n'
        b'for (1..160) {\n'
        b'    for my $nf (glob("/sys/class/input/event*/device/name")) {\n'
        b'        my $ev = ($nf =~ m{/sys/class/input/(event\\d+)/}) ? $1 : next;\n'
        b'        my $ph = slurp("/sys/class/input/$ev/device/phys");\n'
        b'        if ($ph eq "gizlet-vpad/slot0") { $vpad_ev = $ev; last; }\n'
        b'    }\n'
        b'    last if defined $vpad_ev;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "vpad did not reappear after restart\\n" unless defined $vpad_ev;\n'
        b'sysopen(my $vfd2, "/dev/input/$vpad_ev", O_RDONLY | O_NONBLOCK) or die "open vpad2: $!\\n";\n'
        b'my $EVIOCGKEY_96 = 0x80604518;\n'
        b'my $kbits = "\\0" x 96;\n'
        b'my $sel_held = 0;\n'
        b'for (1..40) {\n'
        b'    ioctl($vfd2, $EVIOCGKEY_96, $kbits) or die "EVIOCGKEY: $!\\n";\n'
        b'    if ((vec($kbits, 0x13a, 1)) == 1) { $sel_held = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "held BTN_SELECT was not seeded onto vpad on start\\n" unless $sel_held;\n'
        b'print "inputd-seed-ok\\n";\n'
        b'close($vfd2);\n'
        b'ioctl($u, $UI_DEV_DESTROY, 0);\n'
        b'close($u);\n'
        b'my $gone = 0;\n'
        b'for (1..100) {\n'
        b'    if (!-e "/sys/class/input/$vpad_ev") { $gone = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "vpad lingered after physical unplug\\n" unless $gone;\n'
        b'print "inputd-unplug-ok\\n";\n'
    )
    send(console, script, "/tmp/inputd-e2e.pl")
    expect_lines(
        console,
        "perl /tmp/inputd-e2e.pl || journalctl -b -n 30 --no-pager -u gizlet-inputd.service; rm -f /tmp/inputd-e2e.pl",
        b"inputd-perms-ok",
        b"inputd-forward-ok",
        b"inputd-status-ok",
        b"inputd-seed-ok",
        b"inputd-unplug-ok",
    )


USER_A = "dev.gizlet.test-user-a"


def check_uinput_broker(console):
    """Verifies the per-app GIZLET_UINPUT_SOCK broker end-to-end against the real Linux kernel:
    non-root apps receive a per-UID socket while /dev/uinput stays EACCES, can create a real kernel
    /dev/input/event* device, inject allowed keys (KEY_A), have forbidden system keys
    (KEY_POWER / BTN_MODE / KEY_VOLUMEUP) dropped, and see the kernel device disappear immediately
    upon disconnect/exit."""
    script = (
        b'use strict;\n'
        b'use warnings;\n'
        b'use Socket qw(PF_UNIX SOCK_STREAM sockaddr_un);\n'
        b'use Fcntl qw(O_RDONLY O_RDWR O_NONBLOCK);\n'
        b'use POSIX qw(EACCES);\n'
        b'my $sock = $ENV{GIZLET_UINPUT_SOCK} // die "missing GIZLET_UINPUT_SOCK\\n";\n'
        b'die "bad sock path: $sock\\n" unless $sock =~ m{^/run/gizlet/uinput/[0-9a-f]{16}-\\d+\\.sock$};\n'
        b'my @st = stat($sock) or die "stat sock: $!\\n";\n'
        b'my @dst = stat("/run/gizlet/uinput") or die "stat dir: $!\\n";\n'
        b'die "bad sock owner/mode\\n" unless -S $sock && $st[4] == $< && ($st[2] & 0777) == 0600;\n'
        b'die "bad dir owner/mode\\n" unless $dst[4] == 0 && ($dst[2] & 0777) == 0755;\n'
        b'print "uinput-sock-perms-ok\\n";\n'
        b'if (sysopen(my $raw, "/dev/uinput", O_RDWR)) { die "opened /dev/uinput unexpectedly\\n"; }\n'
        b'die "expected EACCES on /dev/uinput, got $!\\n" unless $! == EACCES;\n'
        b'print "uinput-eacces\\n";\n'
        b'socket(my $s, PF_UNIX, SOCK_STREAM, 0) or die "socket: $!\\n";\n'
        b'connect($s, sockaddr_un($sock)) or die "connect: $!\\n";\n'
        b'sub send_all {\n'
        b'    my ($fh, $buf) = @_;\n'
        b'    my $off = 0;\n'
        b'    while ($off < length($buf)) {\n'
        b'        my $n = syswrite($fh, $buf, length($buf) - $off, $off);\n'
        b'        die "syswrite: $!\\n" unless defined $n;\n'
        b'        $off += $n;\n'
        b'    }\n'
        b'}\n'
        b'sub read_line {\n'
        b'    my ($fh) = @_;\n'
        b'    my $line = "";\n'
        b'    my $deadline = time() + 5;\n'
        b'    while (time() <= $deadline) {\n'
        b'        my $rin = ""; vec($rin, fileno($fh), 1) = 1;\n'
        b'        my $ready = select($rin, undef, undef, 0.2);\n'
        b'        next unless $ready > 0;\n'
        b'        my $ch = "";\n'
        b'        my $n = sysread($fh, $ch, 1);\n'
        b'        die "eof reading line\\n" unless defined($n) && $n > 0;\n'
        b'        $line .= $ch;\n'
        b'        return $line if $ch eq "\\n";\n'
        b'    }\n'
        b'    die "timeout reading line\\n";\n'
        b'}\n'
        b'send_all($s, "PING\\n");\n'
        b'my $pong = read_line($s);\n'
        b'die "bad ping reply: $pong" unless $pong eq "PONG\\n";\n'
        b'send_all($s, "CREATE keyboard gizlet-e2e-kbd\\n");\n'
        b'my $created = read_line($s);\n'
        b'die "bad create reply: $created" unless $created eq "OK\\n";\n'
        b'print "uinput-create-ok\\n";\n'
        b'my ($evname, $evfh);\n'
        b'for (1..100) {\n'
        b'    for my $namefile (glob("/sys/class/input/event*/device/name")) {\n'
        b'        open(my $nf, "<", $namefile) or next;\n'
        b'        my $name = <$nf>;\n'
        b'        close($nf);\n'
        b'        next unless defined($name) && $name eq "gizlet-e2e-kbd\\n";\n'
        b'        if ($namefile =~ m{/sys/class/input/(event\\d+)/device/name$}) {\n'
        b'            my $cand = $1;\n'
        b'            if (sysopen(my $fh, "/dev/input/$cand", O_RDONLY | O_NONBLOCK)) {\n'
        b'                $evname = $cand;\n'
        b'                $evfh = $fh;\n'
        b'                last;\n'
        b'            }\n'
        b'        }\n'
        b'    }\n'
        b'    last if defined $evfh;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "kernel evdev node did not appear or become readable\\n" unless defined $evfh;\n'
        b'sub slurp { open(my $f, "<", $_[0]) or return ""; local $/; my $v = <$f>; close($f); $v =~ s/\\s+$//; $v }\n'
        b'my $bus = slurp("/sys/class/input/$evname/device/id/bustype");\n'
        b'my $ven = slurp("/sys/class/input/$evname/device/id/vendor");\n'
        b'my $prd = slurp("/sys/class/input/$evname/device/id/product");\n'
        b'die "unexpected id $bus:$ven:$prd\\n" unless $bus eq "0006" && $ven eq "475a" && $prd eq "5549";\n'
        b'print "uinput-evdev-ok\\n";\n'
        b'my $drain = "";\n'
        b'while (sysread($evfh, $drain, 240)) {}\n'
        b'send_all($s,\n'
        b'    "EV 1 116 1\\nEV 0 0 0\\nEV 1 116 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 316 1\\nEV 0 0 0\\nEV 1 316 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 115 1\\nEV 0 0 0\\nEV 1 115 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 29 1\\nEV 1 56 1\\nEV 1 111 1\\nEV 1 83 1\\nEV 1 60 1\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 29 0\\nEV 1 56 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 30 1\\nEV 0 0 0\\nEV 1 30 0\\nEV 0 0 0\\n" .\n'
        b'    "EV 1 111 1\\nEV 0 0 0\\nEV 1 111 0\\nEV 0 0 0\\n" .\n'
        b'    "PING\\n");\n'
        b'my $barrier = read_line($s);\n'
        b'die "bad barrier reply: $barrier" unless $barrier eq "PONG\\n";\n'
        b'my ($saw_a_down, $saw_a_up, $saw_del_standalone, $saw_forbidden, $saw_chord) = (0, 0, 0, 0, 0);\n'
        b'my ($ctrl_down, $alt_down) = (0, 0);\n'
        b'for (1..40) {\n'
        b'    my $buf = "";\n'
        b'    while (my $n = sysread($evfh, $buf, 24)) {\n'
        b'        last if $n != 24;\n'
        b'        my ($sec, $usec, $type, $code, $val) = unpack("q<q<S<S<l<", $buf);\n'
        b'        if ($type == 1) {\n'
        b'            $ctrl_down = ($val != 0) if $code == 29;\n'
        b'            $alt_down = ($val != 0) if $code == 56;\n'
        b'            $saw_a_down = 1 if $code == 30 && $val == 1;\n'
        b'            $saw_a_up = 1 if $code == 30 && $val == 0;\n'
        b'            $saw_forbidden = 1 if $code == 116 || $code == 316 || $code == 115;\n'
        b'            $saw_chord = 1 if $val == 1 && (($ctrl_down && $alt_down && ($code == 111 || $code == 83)) || ($alt_down && $code == 60));\n'
        b'            $saw_del_standalone = 1 if !$ctrl_down && !$alt_down && $code == 111 && $val == 1;\n'
        b'        }\n'
        b'    }\n'
        b'    last if $saw_a_down && $saw_a_up && $saw_del_standalone;\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "KEY_A/DEL not observed ($saw_a_down,$saw_a_up,$saw_del_standalone)\\n" unless $saw_a_down && $saw_a_up && $saw_del_standalone;\n'
        b'die "forbidden key leaked to kernel evdev\\n" if $saw_forbidden;\n'
        b'die "console shortcut chord leaked to kernel evdev\\n" if $saw_chord;\n'
        b'print "uinput-events-ok\\n";\n'
        b'close($evfh);\n'
        b'close($s);\n'
        b'my $gone = 0;\n'
        b'for (1..100) {\n'
        b'    if (!-e "/sys/class/input/$evname") { $gone = 1; last; }\n'
        b'    select(undef, undef, undef, 0.05);\n'
        b'}\n'
        b'die "device $evname lingered after disconnect\\n" unless $gone;\n'
        b'print "uinput-gone-ok\\n";\n'
    )
    send(console, script, "/tmp/uinput-e2e.pl")
    expect_lines(
        console,
        f"gizlet run {USER_A} 'perl /tmp/uinput-e2e.pl'; "
        "rm -f /tmp/uinput-e2e.pl; "
        "echo uinput-socks=$(find /run/gizlet/uinput -maxdepth 1 -name '*.sock' | wc -l); "
        "echo uinput-devs=$(grep -rl '^gizlet-e2e-kbd$' /sys/class/input/event*/device/name 2>/dev/null | wc -l)",
        b"uinput-sock-perms-ok",
        b"uinput-eacces",
        b"uinput-create-ok",
        b"uinput-evdev-ok",
        b"uinput-events-ok",
        b"uinput-gone-ok",
        b"uinput-socks=0",
        b"uinput-devs=0",
    )

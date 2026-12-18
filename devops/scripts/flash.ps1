[CmdletBinding(PositionalBinding=$false)]
param(
    [string]$Image,
    [Nullable[uint32]]$DiskNumber,
    [ValidateSet('update', 'erase')][string]$Mode
)

if (-not $Image -or $null -eq $DiskNumber -or -not $Mode) {
    throw 'Usage: flash.ps1 -Image FILE -DiskNumber N -Mode update|erase'
}

function Assert-TargetDisk($disk) {
    $now = Get-Disk -Number $disk.Number
    if ($now.IsBoot -or $now.IsSystem -or $now.BusType -notin 'USB', 'SD', 'MMC') {
        throw 'Expected an external or removable data disk.'
    }
    if ($now.BusType -ne $disk.BusType -or $now.Size -ne $disk.Size -or $now.UniqueId -ne $disk.UniqueId) {
        throw "Disk $($disk.Number) changed since it was selected."
    }
}

# Fixed p3 size (MiB) for storage-v2 cards: <10 GiB -> 1536, <24 GiB -> 2048, >=24 GiB -> 4096.
function Get-TargetP3Mib([long]$diskBytes) {
    if ($diskBytes -lt 10737418240L) { return 1536L }
    if ($diskBytes -lt 25769803776L) { return 2048L }
    return 4096L
}

# Returns $true when $raw's FAT16 boot partition (partition 1) has a root file
# named `features` containing a line equal to $feature.
function Test-ImageFeature([string]$raw, [string]$feature) {
    $file = [IO.File]::OpenRead($raw)
    try {
        $mbr = New-Object byte[] 512
        if ($file.Read($mbr, 0, 512) -ne 512) { return $false }
        if ($mbr[510] -ne 0x55 -or $mbr[511] -ne 0xAA) { return $false }
        $p1Start = [long][BitConverter]::ToUInt32($mbr, 454)
        $p1Sectors = [long][BitConverter]::ToUInt32($mbr, 458)
        if ($p1Start -le 0 -or $p1Sectors -le 0) { return $false }
        $bpb = New-Object byte[] 512
        [void]$file.Seek($p1Start * 512, [IO.SeekOrigin]::Begin)
        if ($file.Read($bpb, 0, 512) -ne 512) { return $false }
        $sectorSize = [int][BitConverter]::ToUInt16($bpb, 11)
        $clusterSectors = [int]$bpb[13]
        $reserved = [int][BitConverter]::ToUInt16($bpb, 14)
        $fatCount = [int]$bpb[16]
        $rootEntries = [int][BitConverter]::ToUInt16($bpb, 17)
        $fatSectors = [int][BitConverter]::ToUInt16($bpb, 22)
        if ($sectorSize -ne 512 -or $clusterSectors -le 0 -or $reserved -le 0 -or
            $fatCount -le 0 -or $rootEntries -le 0 -or $fatSectors -le 0) { return $false }
        $rootStart = ($p1Start + $reserved + $fatCount * $fatSectors) * 512L
        $rootBytes = [long]([math]::Ceiling($rootEntries * 32 / 512.0) * 512)
        $dataStart = $rootStart + $rootBytes
        $rootDir = New-Object byte[] $rootBytes
        [void]$file.Seek($rootStart, [IO.SeekOrigin]::Begin)
        if ($file.Read($rootDir, 0, $rootDir.Length) -ne $rootDir.Length) { return $false }
        for ($off = 0; $off + 32 -le $rootDir.Length; $off += 32) {
            if ($rootDir[$off] -eq 0) { break }
            if ($rootDir[$off] -eq 0xE5) { continue }
            $attr = $rootDir[$off + 11]
            if ($attr -eq 0x0F -or ($attr -band 0x18) -ne 0) { continue }
            $name = [Text.Encoding]::ASCII.GetString($rootDir, $off, 11)
            if ($name -ceq 'FEATURES   ') {
                $cluster = [long][BitConverter]::ToUInt16($rootDir, $off + 26)
                $size = [long][BitConverter]::ToUInt32($rootDir, $off + 28)
                if ($cluster -lt 2 -or $size -le 0 -or $size -gt $clusterSectors * 512) { return $false }
                $buf = New-Object byte[] $size
                [void]$file.Seek($dataStart + ($cluster - 2) * $clusterSectors * 512L, [IO.SeekOrigin]::Begin)
                if ($file.Read($buf, 0, $buf.Length) -ne $buf.Length) { return $false }
                $lines = ([Text.Encoding]::ASCII.GetString($buf) -replace "`r", '') -split "`n"
                return ($lines -ccontains $feature)
            }
        }
        return $false
    } finally { $file.Dispose() }
}

# Extends partition 3 of the image's MBR in $mbr for a disk of $diskBytes:
#   - For storage-v2 images with room for target_p3_mib + 512 MiB p4, caps p3 to
#     target_p3_mib and leaves p4 empty for first-boot exFAT initialization.
#   - For older images or tiny disks, extends p3 to the end of the disk (1 MiB aligned).
# Grow-DataFilesystem then grows the ext4 filesystem inside partition 3.
function Grow-DataPartition([byte[]]$mbr, [long]$diskBytes, [bool]$storageV2 = $false) {
    $entry = 478 # partition 3 of the four at byte 446
    $start = [long][BitConverter]::ToUInt32($mbr, $entry + 8)
    $maxSectors = [long][math]::Floor($diskBytes / 512 / 2048) * 2048 - $start
    if ($start + $maxSectors -gt 4294967295) { $maxSectors = 4294967295 - $start }
    if ($mbr[$entry + 4] -ne 0x83 -or $start -le 0 -or $maxSectors -le 0) {
        throw 'Unexpected partition table in the image.'
    }
    $sectors = $maxSectors
    if ($storageV2) {
        $targetP3Sectors = (Get-TargetP3Mib $diskBytes) * 2048L
        $minP4Sectors = 512L * 2048L
        if ($maxSectors -ge $targetP3Sectors + $minP4Sectors) {
            $sectors = $targetP3Sectors
        }
    }
    [Array]::Copy([BitConverter]::GetBytes([uint32]$sectors), 0, $mbr, $entry + 12, 4)
}

# Grows the image's ext4 data filesystem, offline, to fill partition 3 of the
# grown $mbr, as the 4 KiB blocks to write over the card after the image: a
# list of card byte offsets and blocks, primary superblock last, so a write cut
# short leaves the image's filesystem as it was. The same as grown_data in
# flash.sh, which explains the layout; an image without it (an older release)
# gives no blocks, and the card's first boot grows its filesystem instead.
function Grow-DataFilesystem([byte[]]$mbr, [string]$raw) {
    if (-not ('GizletDataGrow' -as [type])) {
        # C# 5, for Windows PowerShell 5.1's compiler.
        Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
public static class GizletDataGrow {
    const long Bpg = 32768;
    static uint[] table;
    static uint Crc(uint c, byte[] b, int off, int len) {
        if (table == null) {
            uint[] t = new uint[256];
            for (uint i = 0; i < 256; i++) {
                uint x = i;
                for (int j = 0; j < 8; j++) x = (x & 1) != 0 ? (x >> 1) ^ 0x82F63B78u : x >> 1;
                t[i] = x;
            }
            table = t;
        }
        for (int i = 0; i < len; i++) c = table[(c ^ b[off + i]) & 255] ^ (c >> 8);
        return c;
    }
    static long Get(byte[] b, int off, int size) {
        long r = 0;
        for (int i = size - 1; i >= 0; i--) r = (r << 8) | b[off + i];
        return r;
    }
    static void Put(byte[] b, int off, int size, long v) {
        for (int i = 0; i < size; i++) b[off + i] = (byte)(v >> (8 * i));
    }
    // Groups 0 and 1 and the powers of 3, 5 and 7 below the group count, in
    // the order grown_data takes them.
    static List<long> Supers(long groups) {
        List<long> s = new List<long>();
        s.Add(0); s.Add(1);
        foreach (long p in new long[] { 3, 5, 7 })
            for (long n = p; n < groups; n *= p) s.Add(n);
        return s;
    }
    static long Overhead(long g, long meta, long itb, List<long> supers, out long hs, out long gd) {
        hs = supers.Contains(g) ? 1 : 0;
        if (g < meta * 64) gd = hs * meta;
        else { long m = g % 64; gd = (m == 0 || m == 1 || m == 63) ? 1 : 0; }
        return hs + gd + 2 + itb;
    }
    static void Add(List<KeyValuePair<long, byte[]>> list, long cardBlock, byte[] from, int index) {
        byte[] block = new byte[4096];
        Array.Copy(from, index * 4096, block, 0, 4096);
        list.Add(new KeyValuePair<long, byte[]>(cardBlock * 4096, block));
    }
    // head: the image's first 8 KiB of the data partition, at startSector.
    public static List<KeyValuePair<long, byte[]>> Blocks(byte[] head, long startSector, long sectors) {
        List<KeyValuePair<long, byte[]>> list = new List<KeyValuePair<long, byte[]>>();
        if (startSector % 8 != 0 || head.Length < 8192) return list;
        long bas = startSector / 8;
        byte[] sb = new byte[1024];
        Array.Copy(head, 1024, sb, 0, 1024);
        long incompat = Get(sb, 0x60, 4), ro = Get(sb, 0x64, 4);
        if (Get(sb, 0x38, 2) != 0xEF53 || Get(sb, 0x18, 4) != 2 || Get(sb, 0x14, 4) != 0) return list;
        if (Get(sb, 0x20, 4) != Bpg || Get(sb, 0x24, 4) != Bpg || Get(sb, 0x04, 4) != Bpg || Get(sb, 0x150, 4) != 0) return list;
        if ((Get(sb, 0x5C, 4) & 0x210) != 0) return list;
        if ((incompat & 0x290) != 0x290 || (incompat & ~0x22D2L) != 0) return list;
        if ((ro & 0x401) != 0x401 || (ro & 0x210) != 0) return list;
        if (Get(sb, 0xFE, 2) != 64 || Get(sb, 0xCE, 2) != 0 || Get(sb, 0x3A, 2) != 1) return list;
        long meta = Get(sb, 0x104, 4);
        if (meta > 1) return list;
        long ipg = Get(sb, 0x28, 4), isz = Get(sb, 0x58, 2);
        if (ipg <= 0 || ipg >= 65536 || ipg * isz % 4096 != 0) return list;
        long itb = ipg * isz / 4096;
        uint seed = (incompat & 0x2000) != 0 ? (uint)Get(sb, 0x270, 4) : Crc(0xFFFFFFFFu, sb, 0x68, 16);
        long part = sectors / 8;
        long groups = (part + Bpg - 1) / Bpg;
        if (groups <= 1) return list;
        List<long> supers = Supers(groups);
        long hs, gd;
        long last = part - (groups - 1) * Bpg;
        if (last < Overhead(groups - 1, meta, itb, supers, out hs, out gd) + 50) { groups--; last = Bpg; }
        if (groups <= 1) return list;
        long blocks = (groups - 1) * Bpg + last;
        long descBlocks = (groups + 63) / 64;
        byte[] gdt = new byte[descBlocks * 4096];
        Array.Copy(head, 4096, gdt, 0, 64);
        byte[] bitmap = new byte[4096];
        long freeAdd = 0, overAdd = 0;
        for (long g = 1; g < groups; g++) {
            long ov = Overhead(g, meta, itb, supers, out hs, out gd);
            long bb = g * Bpg + hs + gd, free, flags;
            uint csum = 0;
            if (g == groups - 1) {
                free = last - ov; flags = 1;
                for (int i = 0; i < 4096; i++) {
                    long lo = i * 8, v;
                    if (lo + 8 <= ov || lo >= last) v = 255;
                    else if (lo >= ov && lo + 8 <= last) v = 0;
                    else {
                        v = 0;
                        if (lo + 8 > last) v = 255 & ~((1L << (int)(last - lo)) - 1);
                        if (lo < ov) v |= (1L << (int)(ov - lo)) - 1;
                    }
                    bitmap[i] = (byte)v;
                }
                csum = Crc(seed, bitmap, 0, 4096);
            } else {
                free = Bpg - ov; flags = 3;
            }
            freeAdd += free; overAdd += ov;
            int at = (int)(g * 64);
            Put(gdt, at, 4, bb); Put(gdt, at + 4, 4, bb + 1); Put(gdt, at + 8, 4, bb + 2);
            Put(gdt, at + 12, 2, free); Put(gdt, at + 14, 2, ipg); Put(gdt, at + 18, 2, flags);
            Put(gdt, at + 24, 2, csum & 0xFFFF); Put(gdt, at + 28, 2, ipg); Put(gdt, at + 56, 2, csum >> 16);
            byte[] number = new byte[4];
            Put(number, 0, 4, g);
            Put(gdt, at + 30, 2, Crc(Crc(seed, number, 0, 4), gdt, at, 64) & 0xFFFF);
        }
        for (long k = 0; k < descBlocks; k++) {
            if (k < meta) {
                foreach (long g in supers)
                    if (g < groups && g < meta * 64) Add(list, bas + g * Bpg + 1 + k, gdt, (int)k);
            } else {
                foreach (long g in new long[] { k * 64, k * 64 + 1, k * 64 + 63 }) {
                    if (g >= groups) continue;
                    Overhead(g, meta, itb, supers, out hs, out gd);
                    Add(list, bas + g * Bpg + hs, gdt, (int)k);
                }
            }
        }
        Overhead(groups - 1, meta, itb, supers, out hs, out gd);
        Add(list, bas + (groups - 1) * Bpg + hs + gd, bitmap, 0);
        byte[] d = (byte[])sb.Clone();
        Put(d, 0x08, 4, Get(sb, 0x08, 4) * blocks / Bpg); Put(d, 0x154, 4, 0);
        Put(d, 0x04, 4, blocks); Put(d, 0x150, 4, 0);
        Put(d, 0x00, 4, groups * ipg);
        Put(d, 0x10, 4, Get(sb, 0x10, 4) + (groups - 1) * ipg);
        Put(d, 0x0C, 4, Get(sb, 0x0C, 4) + freeAdd); Put(d, 0x158, 4, 0);
        if (Get(sb, 0x248, 4) != 0) Put(d, 0x248, 4, Get(sb, 0x248, 4) + overAdd);
        List<long> order = new List<long>(supers);
        order.RemoveAt(0);
        order.Add(0);
        foreach (long g in order) {
            if (g >= groups) continue;
            Put(d, 0x5A, 2, g & 0xFFFF);
            Put(d, 0x3FC, 4, Crc(0xFFFFFFFFu, d, 0, 1020));
            byte[] block = new byte[4096];
            if (g == 0) {
                // The primary superblock sits 1 KiB into block 0.
                Array.Copy(head, 0, block, 0, 4096);
                Array.Copy(d, 0, block, 1024, 1024);
            } else {
                Array.Copy(d, 0, block, 0, 1024);
            }
            Add(list, bas + g * Bpg, block, 0);
        }
        return list;
    }
}
'@
    }
    $start = [long][BitConverter]::ToUInt32($mbr, 478 + 8)
    $sectors = [long][BitConverter]::ToUInt32($mbr, 478 + 12)
    $head = New-Object byte[] 8192
    $file = [IO.File]::OpenRead($raw)
    try {
        [void]$file.Seek($start * 512, [IO.SeekOrigin]::Begin)
        $filled = 0
        while ($filled -lt $head.Length) {
            $n = $file.Read($head, $filled, $head.Length - $filled)
            if ($n -le 0) { break }
            $filled += $n
        }
    } finally { $file.Dispose() }
    , [GizletDataGrow]::Blocks($head, $start, $sectors)
}

# For an update: the image's MBR with the card's own partition 3 (and partition 4
# on 4-partition storage-v2 cards), or $null unless the card is laid out as the
# image is. Partitions 1 and 2 must match the image's, partition 3 start where
# the image's does and hold the image's ext4 UUID (any non-zero size). Partition 4
# may be empty (3-partition card) or, when $storageV2 is $true, a non-overlapping
# MBR type 0x07 (exFAT) partition; downgrading a 4-partition card with an older
# image lacking storage-v2 is refused. CHS fields are not compared.
# $imageSuper and $cardSuper are the 1 KiB ext4 superblocks of partition 3.
function Get-UpdatedMbr([byte[]]$imageMbr, [byte[]]$cardMbr, [byte[]]$imageSuper, [byte[]]$cardSuper, [bool]$storageV2 = $false) {
    if ($cardMbr[510] -ne 0x55 -or $cardMbr[511] -ne 0xAA) { return $null }
    foreach ($entry in 446, 462) {
        foreach ($at in @(4) + (8..15)) { if ($cardMbr[$entry + $at] -ne $imageMbr[$entry + $at]) { return $null } }
    }
    foreach ($at in @(482) + (486..489)) { if ($cardMbr[$at] -ne $imageMbr[$at]) { return $null } }
    $p3Start = [long][BitConverter]::ToUInt32($cardMbr, 486)
    $p3Size = [long][BitConverter]::ToUInt32($cardMbr, 490)
    if ($p3Start -le 0 -or $p3Size -le 0) { return $null }
    $hasP4 = $false
    foreach ($at in 494..509) { if ($cardMbr[$at] -ne 0) { $hasP4 = $true; break } }
    if ($hasP4) {
        if (-not $storageV2) { return $null }
        if ($cardMbr[498] -ne 0x07) { return $null }
        $p4Start = [long][BitConverter]::ToUInt32($cardMbr, 502)
        $p4Size = [long][BitConverter]::ToUInt32($cardMbr, 506)
        if ($p4Size -le 0 -or $p4Start -lt ($p3Start + $p3Size) -or ($p4Start + $p4Size) -gt 4294967295L) { return $null }
    }
    foreach ($at in @(0x38, 0x39) + (0x68..0x77)) { if ($cardSuper[$at] -ne $imageSuper[$at]) { return $null } }
    if ($imageSuper[0x38] -ne 0x53 -or $imageSuper[0x39] -ne 0xEF) { return $null }
    $updated = [byte[]]$imageMbr.Clone()
    [Array]::Copy($cardMbr, 478, $updated, 478, 32)
    , $updated
}

# The drive letter of partition 1, the FAT boot partition, of disk $number,
# given one if it has none, as 'E:'; $null when it cannot be had.
function Get-BootDrive([int]$number) {
    for ($try = 0; $try -lt 10; $try++) {
        $part = Get-Partition -DiskNumber $number -PartitionNumber 1 -ErrorAction SilentlyContinue
        if ($part -and "$($part.DriveLetter)" -match '^[A-Z]$') { return "$($part.DriveLetter):" }
        if ($part) { try { $part | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction Stop } catch { } }
        Start-Sleep -Milliseconds 500
    }
    $null
}

# Files of the user's own on the boot partition that an update keeps: the ssh
# public keys, a setup file not yet imported, dtbs\selection.txt, and any
# board-selection force-* overrides (Allwinner H700, A133, and future boards).
$GizletBootFiles = 'authorized_keys', 'setup.ini', 'dtbs\selection.txt'

# Updates Gizlet OS on disk $disk from the image $raw: writes everything before
# the data partition, the boot code, U-Boot and the boot and system
# partitions, and keeps the data partition and the card's own partition 3
# entry. The partition table goes last, so a write cut short leaves the old
# one, and running this again finishes the update.
function Update-Card([string]$raw, $disk) {
    $number = $disk.Number
    $diskName = "Disk $number"
    $imageMbr = New-Object byte[] 512
    $imageSuper = New-Object byte[] 1024
    $cardMbr = New-Object byte[] 512
    $cardSuper = New-Object byte[] 1024
    $imageModels = New-Object byte[] 512
    $cardModels = New-Object byte[] 512
    $source = [IO.File]::OpenRead($raw)
    $target = $null
    $lock = $null
    $offline = $false
    $kept = @()
    $keptDtbs = @()
    $keep = Join-Path ([IO.Path]::GetTempPath()) ('gizlet-boot-files-' + [guid]::NewGuid())
    try {
        [void]$source.Read($imageMbr, 0, 512)
        if ($source.Read($imageModels, 0, 512) -ne 512) { throw 'Incomplete image header.' }
        $start = [long][BitConverter]::ToUInt32($imageMbr, 486)
        $head = $start * 512
        if ($head -le 0 -or $head % 1MB -ne 0 -or $head + 2048 -gt $source.Length) {
            throw 'Unexpected partition table in the image.'
        }
        [void]$source.Seek($head + 1024, [IO.SeekOrigin]::Begin)
        [void]$source.Read($imageSuper, 0, 1024)
        $probe = [IO.FileStream]::new([GizletRawDisk]::Open("\\.\PhysicalDrive$number"), [IO.FileAccess]::ReadWrite)
        try {
            [void]$probe.Read($cardMbr, 0, 512)
            if ($probe.Read($cardModels, 0, 512) -ne 512) { throw 'Incomplete card header.' }
            [void]$probe.Seek($head + 1024, [IO.SeekOrigin]::Begin)
            [void]$probe.Read($cardSuper, 0, 1024)
        } finally { $probe.Dispose() }
        $storageV2 = Test-ImageFeature $raw 'storage-v2'
        $mbr = Get-UpdatedMbr $imageMbr $cardMbr $imageSuper $cardSuper $storageV2
        if (-not $mbr) {
            $hasP4 = $false
            foreach ($at in 494..509) { if ($cardMbr[$at] -ne 0) { $hasP4 = $true; break } }
            if ($hasP4 -and -not $storageV2) {
                throw "$diskName uses the 4-partition storage-v2 layout and cannot be updated with an older image lacking storage-v2; nothing was written. Use a newer image or -Mode erase."
            }
            throw "$diskName does not hold Gizlet OS laid out as this image, so it cannot be updated; nothing was written. Use -Mode erase only to replace the whole card."
        }
        # The user's own files on the boot partition, put back after the write.
        $drive = Get-BootDrive $number
        if ($drive) {
            $models = [Text.Encoding]::ASCII.GetString($imageModels).TrimEnd([char]0) -split "`n"
            if ($models[0] -ceq 'GIZLET-UPDATE-MODELS-1' -and
                [Convert]::ToBase64String($imageModels) -cne [Convert]::ToBase64String($cardModels)) {
                $log = Join-Path "$drive\" 'gizlet.log'
                $observed = @(if (Test-Path -LiteralPath $log -PathType Leaf) {
                    Select-String -LiteralPath $log -CaseSensitive -Pattern '^\[\s*[0-9.]+\] Machine model: (.+)$' |
                        ForEach-Object { $_.Matches[0].Groups[1].Value }
                })
                if ($observed.Count -ne 1 -or ($models | Select-Object -Skip 1) -cnotcontains $observed[0]) {
                    throw "Cannot verify that this image supports this card's board and display. Keep this card and use a spare card for a fresh installation."
                }
            }
            $filesToKeep = @($GizletBootFiles)
            $filesToKeep += @(
                Get-ChildItem -LiteralPath "$drive\" -Filter 'force-*' -File -ErrorAction SilentlyContinue |
                    Where-Object {
                        -not ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
                        $_.Name -match '^force-[A-Za-z0-9._-]+$'
                    } |
                    ForEach-Object { $_.Name }
            )
            foreach ($file in ($filesToKeep | Select-Object -Unique)) {
                if (Test-Path -LiteralPath "$drive\$file" -PathType Leaf) {
                    $dest = Join-Path $keep $file
                    $destDir = Split-Path -Parent $dest
                    if (-not (Test-Path -LiteralPath $destDir)) { New-Item -ItemType Directory -Path $destDir -Force | Out-Null }
                    Copy-Item -LiteralPath "$drive\$file" -Destination $dest
                    $kept += $file
                }
            }
            # One-way migration from pre-v0.13.0 force-* root flags (preserving old boot.cmd precedence)
            # when the card has no dtbs\selection.txt yet.
            $selDest = Join-Path $keep 'dtbs\selection.txt'
            if (-not (Test-Path -LiteralPath $selDest -PathType Leaf)) {
                $legacyMap = @(
                    @('force-r36s', 'r36s-v30.dtb'),
                    @('force-r36max-1024', 'r36max-1024.dtb'),
                    @('force-r36s-v12', 'r36s-v12.dtb'),
                    @('force-g80c', 'g80c.dtb'),
                    @('force-r36s-v20', 'r36s-v20.dtb')
                )
                foreach ($pair in $legacyMap) {
                    if (Test-Path -LiteralPath ("$drive\" + $pair[0]) -PathType Leaf) {
                        $destDir = Split-Path -Parent $selDest
                        if (-not (Test-Path -LiteralPath $destDir)) { New-Item -ItemType Directory -Path $destDir -Force | Out-Null }
                        [IO.File]::WriteAllText($selDest, $pair[1] + "`n", [Text.UTF8Encoding]::new($false))
                        $kept += 'dtbs\selection.txt'
                        break
                    }
                }
            }
            if (Test-Path -LiteralPath "$drive\dtbs" -PathType Container) {
                foreach ($item in (Get-ChildItem -LiteralPath "$drive\dtbs" -File -Filter '*.dtb')) {
                    $destDir = Join-Path $keep 'dtbs-custom'
                    if (-not (Test-Path -LiteralPath $destDir)) { New-Item -ItemType Directory -Path $destDir -Force | Out-Null }
                    Copy-Item -LiteralPath $item.FullName -Destination (Join-Path $destDir $item.Name)
                    $keptDtbs += $item.Name
                }
            }
        } else {
            # The update rewrites the boot partition, so its files must be kept first.
            throw "Cannot read the boot partition of $diskName to keep its authorized_keys and setup.ini; nothing was written."
        }
        # Windows blocks writes under a mounted volume: the disk goes offline
        # where it can, or the boot partition's volume is locked and dismounted.
        Assert-TargetDisk $disk
        Set-Disk -Number $number -IsReadOnly $false
        try { Set-Disk -Number $number -IsOffline $true; $offline = $true } catch { }
        if (-not $offline -and $drive) { $lock = [GizletRawDisk]::LockVolume($drive) }
        $target = [IO.FileStream]::new([GizletRawDisk]::Open("\\.\PhysicalDrive$number"), [IO.FileAccess]::ReadWrite)
        $buffer = New-Object byte[] (4MB)
        [void]$source.Seek(0, [IO.SeekOrigin]::Begin)
        $written = 0L
        Write-Host "Updating $diskName ..."
        while ($written -lt $head) {
            $want = [int][math]::Min($buffer.Length, $head - $written)
            $filled = 0
            while ($filled -lt $want) {
                $n = $source.Read($buffer, $filled, $want - $filled)
                if ($n -le 0) { throw 'The image is cut short.' }
                $filled += $n
            }
            # Sector 0, the partition table, is written last.
            $skip = if ($written -eq 0) { 512 } else { 0 }
            [void]$target.Seek($written + $skip, [IO.SeekOrigin]::Begin)
            $target.Write($buffer, $skip, $filled - $skip)
            $written += $filled
            Write-Host -NoNewline ("`r{0} / {1} MB" -f [int]($written / 1MB), [int]($head / 1MB))
        }
        [void]$target.Seek(0, [IO.SeekOrigin]::Begin)
        $target.Write($mbr, 0, 512)
        $target.Flush()
        Write-Host ''
    } catch {
        # $keep is outside the work directory, which is removed, so the copies stay.
        if ($kept -or $keptDtbs) {
            Write-Host ''
            Write-Host ('The boot partition''s own files (authorized_keys, setup.ini, dtbs\selection.txt) are kept in' + " $keep" + '; copy them back after writing the card again.')
        }
        throw
    } finally {
        if ($target) { $target.Dispose() }
        if ($lock) { $lock.Dispose() }
        $source.Dispose()
        if ($offline) { Set-Disk -Number $number -IsOffline $false }
    }
    Update-Disk -Number $number
    if ($kept -or $keptDtbs) {
        $drive = Get-BootDrive $number
        if ($drive) {
            $hasDtbs = Test-Path -LiteralPath "$drive\dtbs" -PathType Container
            foreach ($file in $kept) {
                if ($file -like 'dtbs\*' -and -not $hasDtbs) { continue }
                Copy-Item -LiteralPath (Join-Path $keep $file) -Destination "$drive\$file" -Force
            }
            if ($hasDtbs) {
                foreach ($name in $keptDtbs) {
                    $targetPath = "$drive\dtbs\$name"
                    if (-not (Test-Path -LiteralPath $targetPath)) {
                        Copy-Item -LiteralPath (Join-Path (Join-Path $keep 'dtbs-custom') $name) -Destination $targetPath
                    }
                }
            }
            Remove-Item -Recurse -Force $keep -ErrorAction SilentlyContinue
        } else {
            Write-Host ('Warning: cannot put the boot partition''s own files back; copy them from' + " $keep")
        }
    }
}

& {
    $ErrorActionPreference = 'Stop'
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { throw 'Open PowerShell as Administrator and run this again.' }

    if (-not (Test-Path -LiteralPath $Image -PathType Leaf)) { throw "No such image: $Image" }
    $image = (Resolve-Path -LiteralPath $Image).ProviderPath
    $disk = Get-Disk -Number $DiskNumber
    Assert-TargetDisk $disk
    $diskName = "Disk $DiskNumber"
    Write-Host "$Mode $diskName ($($disk.FriendlyName), $($disk.Size) bytes) from $image"
    if ($Mode -eq 'erase') { Write-Host 'All data on the disk will be erased.' }
    else { Write-Host 'Boot and system will be replaced. The data partition will be kept.' }
    if ((Read-Host "Type $diskName to continue") -ne $diskName) { throw 'Cancelled.' }
    $work = Join-Path ([IO.Path]::GetTempPath()) ('gizlet-' + [guid]::NewGuid())
    New-Item -ItemType Directory $work | Out-Null
    try {
        # Unpack before the card is touched, so a corrupt image changes nothing.
        $raw = $image
        if ($image -like '*.gz') {
            Write-Host 'Unpacking the image ...'
            $raw = Join-Path $work 'card.img'
            $gz = [IO.Compression.GZipStream]::new([IO.File]::OpenRead($image), [IO.Compression.CompressionMode]::Decompress)
            $out = [IO.File]::Create($raw)
            try { $gz.CopyTo($out) } finally { $out.Dispose(); $gz.Dispose() }
        }
        $imageBytes = (Get-Item -LiteralPath $raw).Length
        Assert-TargetDisk $disk
        if ($disk.Size -lt $imageBytes) { throw 'The card is smaller than the image.' }

        # Windows PowerShell's FileStream refuses \\.\ device paths; open the disk with CreateFile.
        if (-not ('GizletRawDisk' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class GizletRawDisk {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr security,
        uint disposition, uint flags, IntPtr template);
    public static SafeFileHandle Open(string name) {
        // GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, OPEN_EXISTING, FILE_FLAG_WRITE_THROUGH
        SafeFileHandle handle = CreateFile(name, 0xC0000000, 3, IntPtr.Zero, 3, 0x80000000, IntPtr.Zero);
        if (handle.IsInvalid) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        return handle;
    }
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool DeviceIoControl(SafeFileHandle device, uint code, IntPtr input, uint inputSize,
        IntPtr output, uint outputSize, out uint returned, IntPtr overlapped);
    // Locks and dismounts a volume such as "E:", so the disk's sectors under it
    // can be written while the handle stays open.
    public static SafeFileHandle LockVolume(string drive) {
        SafeFileHandle handle = Open("\\\\.\\" + drive);
        uint returned;
        // FSCTL_LOCK_VOLUME, FSCTL_DISMOUNT_VOLUME
        if (!DeviceIoControl(handle, 0x90018, IntPtr.Zero, 0, IntPtr.Zero, 0, out returned, IntPtr.Zero) ||
            !DeviceIoControl(handle, 0x90020, IntPtr.Zero, 0, IntPtr.Zero, 0, out returned, IntPtr.Zero)) {
            int error = Marshal.GetLastWin32Error();
            handle.Dispose();
            throw new System.ComponentModel.Win32Exception(error);
        }
        return handle;
    }
}
'@
        }

        if ($mode -eq 'update') {
            Update-Card $raw $disk
        } else {
            # The image is open before anything on the card changes, so a file that
            # cannot be read leaves the card as it was.
            $mbr = New-Object byte[] 512
            $source = [IO.File]::OpenRead($raw)
            [void]$source.Read($mbr, 0, 512)
            [void]$source.Seek(0, [IO.SeekOrigin]::Begin)
            $storageV2 = Test-ImageFeature $raw 'storage-v2'
            Grow-DataPartition $mbr $disk.Size $storageV2
            $grow = Grow-DataFilesystem $mbr $raw
            $target = $null
            $offline = $false
            try {
                # --- write. Windows blocks writes over a mounted volume, and often will not take a
                # removable disk offline, so the partition table is cleared first: then no volume
                # holds the disk. Offline is tried as well where it is supported.
                Assert-TargetDisk $disk
                Set-Disk -Number $disk.Number -IsReadOnly $false
                if ($disk.PartitionStyle -ne 'RAW') { Clear-Disk -Number $disk.Number -RemoveData -RemoveOEM -Confirm:$false }
                try { Set-Disk -Number $disk.Number -IsOffline $true; $offline = $true } catch { }
                $target = [IO.FileStream]::new([GizletRawDisk]::Open("\\.\PhysicalDrive$($disk.Number)"), [IO.FileAccess]::ReadWrite)
                $buffer = New-Object byte[] (4MB)
                $written = 0L
                Write-Host "Writing $diskName, about a minute ..."
                while ($true) {
                    # Fill the whole buffer: writes to a disk must be whole sectors.
                    $filled = 0
                    while ($filled -lt $buffer.Length) {
                        $n = $source.Read($buffer, $filled, $buffer.Length - $filled)
                        if ($n -le 0) { break }
                        $filled += $n
                    }
                    if ($filled -eq 0) { break }
                    if ($written -eq 0) { [Array]::Copy($mbr, $buffer, 512) }
                    $length = [int]([math]::Ceiling($filled / 512) * 512)
                    if ($length -gt $filled) { [Array]::Clear($buffer, $filled, $length - $filled) }
                    $target.Write($buffer, 0, $length)
                    $written += $filled
                    Write-Host -NoNewline ("`r{0} / {1} MB" -f [int]($written / 1MB), [int]($imageBytes / 1MB))
                    if ($filled -lt $buffer.Length) { break }
                }
                foreach ($block in $grow) {
                    [void]$target.Seek($block.Key, [IO.SeekOrigin]::Begin)
                    $target.Write($block.Value, 0, $block.Value.Length)
                }
                $target.Flush()
                Write-Host ''
            } finally {
                if ($target) { $target.Dispose() }
                $source.Dispose()
                if ($offline) { Set-Disk -Number $disk.Number -IsOffline $false }
            }
            Update-Disk -Number $disk.Number
        }
    } finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
    Write-Host ''
    if ($mode -eq 'update') {
        Write-Host 'Done: Gizlet OS is updated and the data partition kept. Eject the card, put it in the R36S and switch it on.'
    } else {
        Write-Host 'Done. Eject the card, put it in the R36S and switch it on.'
    }
}

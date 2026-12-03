# Game Console R36S. Hardkernel cfgload sources boot.scr on TF1.
setenv gizlet_root PARTUUID=36335030-02
setenv gizlet_dtb r36s.dtb
if test "${hwrev}" = rg351v && test -e mmc 1:1 r36max-1024.dtb; then
    if test -e mmc 1:1 force-r36s; then
        echo Using R36S display override
    else
        setenv gizlet_dtb r36max-1024.dtb
        setenv gizlet_root /dev/mmcblk1p2
    fi
fi
setenv bootargs "console=tty0 console=ttyS2,1500000n8 root=${gizlet_root} rootfstype=squashfs rootwait ro"
# Without a serial cable, uboot.log on this partition shows the last stage reached.
setenv gizlet_log 0x08000000
setenv gizlet_stage script
env export -t ${gizlet_log} gizlet_stage hwrev dtb_name gizlet_dtb bootargs
save mmc 1:1 ${gizlet_log} uboot.log ${filesize}
if fatload mmc 1:1 0x09000000 Image && fatload mmc 1:1 0x01f00000 ${gizlet_dtb}; then
    setenv gizlet_stage booti
    env export -t ${gizlet_log} gizlet_stage hwrev dtb_name gizlet_dtb bootargs
    save mmc 1:1 ${gizlet_log} uboot.log ${filesize}
    booti 0x09000000 - 0x01f00000
    setenv gizlet_stage booti-returned
else
    setenv gizlet_stage load-failed
fi
env export -t ${gizlet_log} gizlet_stage hwrev dtb_name gizlet_dtb bootargs
save mmc 1:1 ${gizlet_log} uboot.log ${filesize}

"""What the QEMU suites check, one module per subject. qemu_test.py picks the suite.

A new check goes in the module of its subject, or in a new one, and the suite that
runs it calls it. Modules may use guest, card_files and packages; those use no other.
"""

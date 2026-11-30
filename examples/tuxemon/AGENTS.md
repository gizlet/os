# Tuxemon example

This directory demonstrates packaging an existing Python game for the R36S.
Keep upstream game code and assets at the revision pinned in `scripts/dev.sh`.
Put handheld integration in `app/`.

Use `scripts/dev.sh run`, `scripts/dev.sh build`, `scripts/dev.sh test`, and
`scripts/dev.sh package`. Use `scripts/check-project.py` to run the pinned
`gizlet/skill` checker against this directory. See `README.md` for prerequisites,
controls, and the physical-device checks.

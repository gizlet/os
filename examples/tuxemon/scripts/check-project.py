"""Run the Gizlet project checker with the examples' sideloading policy."""

import argparse
import runpy
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checker", type=Path, help="path to gizlet-dev/scripts/check-project.py")
    checker = runpy.run_path(str(parser.parse_args().checker))
    project = Path(__file__).resolve().parents[1]

    checker["check_files"](project)
    checker["check_manifest"](project)
    checker["check_commands"](project)
    checker["check_ci"](project.parents[1])
    checker["check_assets"](project)

    store_only = {
        ("ci", "No workflow publishes through gizlet/.github's store-release.yml."),
        ("listing", "gizlet.toml names no icon, so the Store keeps the gizlet unlisted."),
        ("listing", "gizlet.toml names no cover, so large Store and Launcher cards show the icon on a plain background."),
        ("listing", "gizlet.toml lists no screenshots; add real 640x480 captures of the app."),
        ("listing", "gizlet.toml names no about pages for the gizlet page."),
    }
    errors = 0
    for level, rule, message in checker["findings"]:
        if (rule, message.split(" See ", 1)[0]) in store_only:
            level = "sideload"
        print(f"{level}: {rule}: {message}")
        errors += level == "error"
    print(f"{errors} example error(s) in {project}")
    return bool(errors)


if __name__ == "__main__":
    raise SystemExit(main())

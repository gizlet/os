"""Adapt upstream Tuxemon's platform defaults to the R36S."""

import os
import signal
import sys
from importlib.util import find_spec
from pathlib import Path

os.chdir(Path(find_spec("run_tuxemon").origin).resolve().parent)
dependencies = Path(__file__).resolve().parent / "deps"
if dependencies.is_dir():
    sys.path.insert(0, str(dependencies))

import evdev

from tuxemon.platform import UserStorage

save_dir = Path(os.environ["GIZLET_SAVE_DIR"]).resolve()


def user_storage_dir(self):
    return save_dir / ".tuxemon"


UserStorage.user_dir = user_storage_dir

from tuxemon.platform.const import buttons
from tuxemon.platform.input_device import GamepadSetup
from tuxemon.platform.platform_pygame.events import PygameEventHandler


class HandheldInput(PygameEventHandler):
    def __init__(self, device, swap):
        super().__init__({
            evdev.ecodes.BTN_EAST: buttons.B if swap else buttons.A,
            evdev.ecodes.BTN_SOUTH: buttons.A if swap else buttons.B,
            evdev.ecodes.BTN_DPAD_UP: buttons.UP,
            evdev.ecodes.BTN_DPAD_DOWN: buttons.DOWN,
            evdev.ecodes.BTN_DPAD_LEFT: buttons.LEFT,
            evdev.ecodes.BTN_DPAD_RIGHT: buttons.RIGHT,
            evdev.ecodes.BTN_START: buttons.START,
            evdev.ecodes.BTN_SELECT: buttons.BACK,
        })
        self.device = device

    def process_event(self, input_event):
        pass

    def get_events(self):
        try:
            for event in self.device.read():
                if event.type != evdev.ecodes.EV_KEY or event.code not in self.event_map:
                    continue
                button = self.event_map[event.code]
                if event.value == 1:
                    self.press(button)
                elif event.value == 0:
                    self.release(button)
        except BlockingIOError:
            pass
        yield from super().get_events()


def setup_handheld(self, event_queue, config, resolution):
    for path in evdev.list_devices():
        try:
            device = evdev.InputDevice(path)
        except OSError:
            continue
        if device.name.casefold() == "r36s_gamepad":
            handler = HandheldInput(device, os.environ.get("GIZLET_SWAP_AB") == "1")
            event_queue.set_input(0, 20, handler)
            return handler
        device.close()
    return original_gamepad_setup(self, event_queue, config, resolution)


original_gamepad_setup = GamepadSetup.setup


def main(smoke=False):
    import pygame
    import run_tuxemon
    from tuxemon.user_config import CONFIG

    settings = CONFIG.config_model
    settings.display.resolution_x = 640
    settings.display.resolution_y = 480
    settings.display.fullscreen = not smoke
    settings.display.vsync = False
    settings.display.splash = False
    settings.game.cli_enabled = False
    CONFIG.update_locale("zh_CN" if os.environ.get("GIZLET_LANG") == "zh-CN" else "en_US")
    GamepadSetup.setup = setup_handheld
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    drew_frame = False
    if smoke:
        from tuxemon.client import LocalPygameClient

        draw = LocalPygameClient.draw

        def draw_once(client):
            nonlocal drew_frame
            draw(client)
            assert pygame.display.get_surface().get_size() == (640, 480)
            assert pygame.mixer.get_init()
            pygame.display.update()
            drew_frame = True
            pygame.event.post(pygame.event.Event(pygame.QUIT))

        LocalPygameClient.draw = draw_once
    try:
        run_tuxemon.launch_game([])
    finally:
        pygame.quit()
    if smoke:
        assert drew_frame, "Tuxemon quit before rendering"


if __name__ == "__main__":
    main(smoke=sys.argv[1:] == ["--smoke-test"])

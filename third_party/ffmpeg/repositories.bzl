"""FFmpeg release archives from ffmpeg.org."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

# The release Debian forky's gstreamer1.0-libav is built against, so Debian's
# plugin runs on the runtime's own FFmpeg.
ffmpeg = pinned_files_extension(
    name = "ffmpeg",
    files = {
        "ffmpeg-9.0.2.tar.xz": ["https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz", "8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e"],
    },
    doc = "Provides the pinned FFmpeg source archive.",
)

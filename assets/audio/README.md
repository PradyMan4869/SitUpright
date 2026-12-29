# SitUpright Audio Cues

SitUpright bundles three short Ogg Vorbis audio cues embedded at compile time via `include_bytes!`:

| File | Trigger | Recommended Duration |
|---|---|---|
| `sit_straight.ogg` | Sustained slouch detected (post-debounce) | 0.5–1.5 s gentle chime |
| `stand_up.ogg` | Stand-up timer elapsed while user is present | 1.0–2.0 s rising chime |
| `room_dark.ogg` | Ambient room lighting below threshold | 0.5–1.5 s soft low tone |

## Placeholder Files

The `.ogg` files currently in this directory are **minimal valid Ogg stream placeholders** (empty/silent container headers) so offline builds that reference `include_bytes!` succeed without missing-file errors.

Replace them with real Ogg Vorbis clips encoded with:

```sh
ffmpeg -i input.wav -c:a libvorbis -q:a 3 -ac 1 -ar 22050 sit_straight.ogg
```

Keep total audio asset size well under **1 MB**.

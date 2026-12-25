# winctl

Native Windows desktop, browser, and hardware control engine in Rust and C11.

- **Zero runtime dependencies**: compiled Rust core (`windows-rs`) + C11 native hooks/hardware (`winevent_pump.c`, `hw_native.c`) + C11 shared/static ABI (`winctl.h`).
- **Fast accessibility trees**: single-call bulk UIA caching (`IUIAutomationCacheRequest` + `TreeScope_Subtree`) on a dedicated MTA thread, plus direct loopback CDP over WebSocket for Chromium/Electron apps.
- **3-tier actions**: headless UIA patterns (`Toggle`/`Invoke`/`Value`/`Select`/`Scroll`) -> targeted `PostMessageW` -> DPI-aware focus-guarded `SendInput`.
- **Event-based streaming**: native `SetWinEventHook`, luminance-gated visual frame deltas, and CDP events streamed over Named Pipe NDJSON or C callbacks.
- **Native hardware/firmware**: WASAPI Core Audio (`MMDeviceEnumerator`/`IAudioEndpointVolume`), DDC/CI monitor brightness (`dxva2.dll`) + `\\.\LCD` IOCTL + GPU gamma LUT, native Wi-Fi (`wlanapi.dll`), and Ethernet/NICs (`iphlpapi.dll` + `setupapi.dll`).
- **Extensible registry**: register, store, run, import, and export services, proxies, custom tools, and CDP endpoints (`%LOCALAPPDATA%\winctl\registry.json`, zero hardcoded tooling).
- **Controller passkey elevation gate**: RFC 6238 TOTP secret sealed with Windows DPAPI (`CryptProtectData`), standard `otpauth://` URI for any third-party authenticator, replay/lockout guards, time-bounded leases, and `elevate` (`runas`).

## Layout

```text
include/winctl.h           Stable C11 ABI header (v1)
c/test_abi.c               C11 ABI integration test
crates/winctl-core/        Rust engine + c/winevent_pump.c
crates/winctl-ffi/         cdylib + staticlib (winctl_ffi.dll / .lib)
crates/winctl-cli/         winctl.exe CLI + named-pipe streaming daemon
scripts/test-all.ps1       Full Rust + C ABI test runner
```

## Build

```powershell
cargo build --release --workspace
```

Outputs:
- `target\release\winctl.exe`
- `target\release\winctl_ffi.dll` and `target\release\winctl_ffi.dll.lib`

## CLI

Every command accepts `--json`, `--no-daemon`, and `--pipe <name>`. The background named-pipe daemon auto-starts on demand and exits after `--idle-secs` (default `300`).

```powershell
# Health, windows, CDP discovery
winctl doctor
winctl windows
winctl cdp-targets --ports 9222,9229

# Accessibility snapshot (UIA or direct CDP) with short refs and diffs
winctl snapshot --title "Notepad"
winctl snapshot --title "Notepad" --diff
winctl snapshot --cdp 9222

# Actions (headless UIA / CDP by default; --mode background|foreground; --focus)
winctl click e4
winctl type e3 -t "hello" --clear
winctl key ctrl+s --title "Notepad" --focus
winctl scroll e2 --dy -240

# Background screenshot + Set-of-Mark boxes
winctl shot --title "Notepad" --som -o out.png

# Event-driven wait and live NDJSON event streaming
winctl wait --title "Notepad" --text "Saved" --timeout-ms 5000
winctl watch --title "Notepad" --events foreground,title,value --frame-ms 200 --json

# Single round-trip batch (JSON array or JSONL on stdin)
'{"op":"ping"}','{"op":"windows"}' | winctl batch --json

# Daemon and audit logs
winctl daemon status
winctl daemon stop
winctl logs --tail 30

# Native hardware / firmware
winctl audio list --capture
winctl audio volume 75
winctl audio mute toggle
winctl display list
winctl display brightness 80          # auto: DDC/CI -> \\.\LCD -> GPU gamma LUT
winctl display vcp-get 0x10
winctl wifi status
winctl wifi networks --scan
winctl net list
winctl net enable Ethernet --passkey 123456

# Extensible registry (services, proxies, tools, CDP)
winctl registry add --name corp-proxy --kind proxy --url http://127.0.0.1:8080 --no-proxy localhost,127.0.0.1
winctl registry default-proxy corp-proxy
winctl registry add --name my-tool --kind tool --command pwsh --args -NoProfile,-Command --tags dev --requires-elevation
winctl registry list
winctl registry export -o registry.backup.json
winctl registry import -f registry.backup.json
winctl registry run my-tool --passkey 123456 -- "Get-Date"

# Passkey elevation gate (RFC 6238 TOTP, third-party authenticator compatible, DPAPI sealed)
winctl auth enroll --issuer winctl --account admin   # prints Base32 + otpauth:// URI
winctl auth unlock --code 123456 --ttl-secs 300
winctl auth status
winctl auth lock
winctl elevate --code 123456 -- net enable Ethernet

# Native window, shell open, and hard binary policy
winctl open D:\path\to\video.mp4                    # opens in native Windows Media Player / Photos
winctl open ms-settings:sound                       # opens native Windows Sound Settings
winctl resize --title "Notepad" --x 100 --y 100 --w 900 --h 600
winctl state maximize --title "Notepad"
winctl policy show                                  # default blocks synthetic HTML/browser wrappers
winctl policy set --require-registered-launch true --passkey 123456
winctl policy export -o policy.json

# Native anywhere overlays & global hotkeys (zero browser/WebView)
winctl prompt --at-cursor --handler my-tool --hud
winctl sketch -o sketch.png --handler my-tool --hud   # Shift=box, Alt=arrow, 1-4=color, Tab=chain prompt
winctl snip -o region.png --prompt
winctl pick                                         # eyedropper: #RRGGBB + coords + window
winctl hud --title "Result" --text "Done in 4ms" --ttl-ms 4000
winctl indicator --style mambo                      # mambo | crab | orb | code
winctl live --model path\to\model.fbx --chibi       # native 3D FBX/glTF/VRM (full, --chibi, --bust) + tray + hotkeys
winctl registry handler-fallback primary,backup     # dynamic ordered failover chain (zero hardcoding)
winctl registry handler-set auto                    # switch live: <name> | auto | none (also via tray menu)
winctl registry handler-status
winctl hotkey --bind "alt+shift+space=prompt" --bind "alt+shift+s=sketch" --bind "alt+shift+x=snip" --bind "alt+shift+c=pick"
```

## C ABI

Link against `winctl_ffi.dll.lib` (or static `winctl_ffi.lib`) and include `include/winctl.h`:

```c
#define WINCTL_SHARED
#include "winctl.h"

winctl_ctx_t* ctx = winctl_create();
char* json = NULL;
if (winctl_windows(ctx, 0, &json) == WINCTL_OK) {
    puts(json);
    winctl_string_free(json);
}
winctl_destroy(ctx);
```

Streaming callback:

```c
winctl_watch_opts_t opts = {0};
opts.debounce_ms = 20;
winctl_stream_t* s = winctl_watch_start(ctx, &opts, my_callback, user_data);
/* ... */
winctl_watch_stop(s);
```

## Tests & Logs

```powershell
pwsh -File scripts\test-all.ps1
```

Structured JSONL audit logs are written to `%LOCALAPPDATA%\winctl\logs\winctl.jsonl` (override with `WINCTL_LOG_DIR`, stderr tracing with `WINCTL_LOG=debug` or `-v`).

## Third-Party 3D Model Credits

No 3D models are bundled in this repository; users load local `.fbx` / `.glb` / `.gltf` / `.vrm` files via `--model`. Models used during local testing and demos:

- **(Umamusume) Matikanetannhauser Chibi Race** by [symbol aughhhh (`@yabadiba`)](https://sketchfab.com/3d-models/umamusume-matikanetannhauser-chibi-race-404f85f749c8408586aa969af4134094) — licensed under [CC Attribution](https://creativecommons.org/licenses/by/4.0/) (character IP owned by Cygames, *Umamusume: Pretty Derby*).
- **[FREE DL] Matikanetannhauser Model (FBX + Textures)** by [strawberryPOPsoda](https://www.deviantart.com/strawberrypopsoda/art/%5BFREE-DL%5D-Matikanetannhauser-Model-%28FBX%2B-Textures%29-1344278054) (character IP owned by Cygames, *Umamusume: Pretty Derby*).

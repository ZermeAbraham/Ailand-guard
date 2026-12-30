# ailand-guard

Guardián ligero independiente en Rust para coordinar **Ailand-Rust**, **Smooth**, **Playnite**, **Steam** y **Epic Games Launcher** durante sesiones de juego.

## Garantías de diseño
- **Solo crate `windows = 0.62.2`** (sin Tokio, async, sysinfo, serde ni toml).
- **100 % seguro con anti-cheat (VAC/EAC/Vanguard):** cero inyección de DLLs y cero lectura de memoria (`PROCESS_SYNCHRONIZE` únicamente para esperar la salida real del proceso).
- **Objetivo de recursos:** 2–4 MB de RAM privada, ~0 % de CPU en reposo y durante juego (`WaitForSingleObject` en ticks de 3000 ms).
- **Discord controlado por el usuario:** `ailand-guard` nunca une ni cierra Discord por su cuenta; envía `game_launch` / `game_exit` a `AilandNativeWindow` vía `RegisterWindowMessageW("AilandGuard_Event")` + `%LOCALAPPDATA%\AilandGuard\state.json`.
- **Cierre limpio de Smooth:** usa `smooth.exe --quit` (evita que `--watch` lo relance en plena partida) con fallback `WM_CLOSE` y `smooth.exe --restore`.
- **Cola para Playnite:** registra sesiones ≥ 10 s en `%LOCALAPPDATA%\AilandGuard\sessions_queue.jsonl` sin tocar LiteDB.

## Uso rápido

```powershell
# Compilar en release
cargo build --release

# Verificar rutas autodetectadas
.\ailand-guard.exe --print-paths

# Ejecutar con logs visibles (debug o release)
.\ailand-guard.exe --verbose

# Prueba aislada con un perfil temporal y un solo ciclo
.\ailand-guard.exe --config C:\ruta\test.toml --verbose --once
```

## Punto de extensión futuro (RAM / VRAM y apps con picos)
En `profiles.toml` quedan documentadas `[telemetry]` (desactivado por defecto) y `[suspend_rules."..."]` para apps no indispensables (`wallpaper64.exe`, `ourwallpaper.exe`, `brave.exe`, `chrome.exe`, `msedge.exe`), listas para conectarse en `src/telemetry.rs` sin añadir coste en v1.

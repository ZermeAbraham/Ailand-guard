# Changelog

## v0.2.0 — Detección universal, higiene de ventanas, EcoQoS y relanzamiento fiable de Smooth

- **Detección universal (`src/game_detect.rs`):** detecta juegos en todos los launchers (Steam, Epic, GOG, Xbox, Ubisoft, EA, Riot, Battle.net, emuladores y `custom_game_dirs`) más heurísticas fullscreen D3D/DX12/Vulkan, excluyendo navegadores, reproductores, IDEs, overlays, launchers y anti-cheats. `watched_exes` queda como overrides por juego (`apply_to_all_games = true`).
- **Higiene de ventanas (`src/window_hygiene.rs`):** al iniciar cualquier juego envía `WM_CLOSE` a ventanas principales visibles de Steam (sin matar `steam.exe`), Playnite y otros launchers (Epic, EA, Ubisoft, GOG, Battle.net, Riot, Xbox).
- **Ahorro de energía en segundo plano (`src/power_save.rs`):** aplica EcoQoS (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`) + prioridad reducida a apps secundarias innecesarias durante la partida, protegiendo audio/voz, servicios críticos y juego activo, con restauración limpia al salir y al hacer Alt-Tab.
- **Ciclo de vida fiable de Smooth (`src/smooth_ctl.rs`):** captura la ruta real en ejecución (`QueryFullProcessImageNameW` con fallback a `%LOCALAPPDATA%\Programs\Smooth\smooth.exe`), espera hasta `4000 ms` tras `smooth.exe --quit` + fallback `WM_CLOSE`, rastrea `was_running_before_game` y garantiza relanzamiento con `current_dir`, reintento y logging explícito de errores.
- **Configuración modular (`src/config/`):** división en `mod.rs` + `parse.rs` y actualización de `profiles.default.toml` con defaults universales.
- **Releases automáticos:** workflow `.github/workflows/release.yml` para pruebas, `clippy -D warnings`, compilación release, `.sha256` sin BOM, tag y publicación en GitHub Releases.

## v0.1.0 — Watchdog ligero inicial

- Máquina de 5 estados (`Idle -> PreLaunch -> InGame -> StubResolution -> CooldownAndRestore`), IPC atómico con `Ailand-Rust`, recorte de shell en reposo cuando Smooth está activo y EcoQoS dinámico.

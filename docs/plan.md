# Plan: harness de IA propio en Rust (basado en t3code)

## Contexto
t3code (pingdotgg/t3code, MIT) es un monorepo TypeScript/Effect: server Node + Electron + web React + móvil Expo. Consume mucha RAM (Chromium + 2–3 procesos Node). Objetivo: harness **personal** en Rust nativo, lo más ligero posible, UI estilo Apple sencilla, modificable a gusto. Repo **nuevo, privado**, en la cuenta de GitHub del usuario. Se construye por lotes con `/factory` (Claude) y `/factory2` (Gemini orquesta), repartidos según cuotas semanales.

## Decisiones
- **UI nativa con gpui** (motor de Zed; soporta Windows) + `gpui-component` para controles. Sin webview. Tema claro/oscuro sobrio estilo macOS.
- **No se traduce t3code archivo por archivo** (Effect no se traduce 1:1). Se toma como referencia de arquitectura: `docs/internals/01_architecture.md` (orquestador por eventos, outbox, checkpoints con refs ocultas de git), `03_providers.md` (adaptador por capacidades), `05_remote.md`.
- **Proveedores MVP:** Claude Code (CLI, `stream-json`), OpenCode (vía ACP con el crate `agent-client-protocol`, o `opencode serve` HTTP+SSE; se decide en la spec del lote).
- **Antigravity NO se conecta al harness.** Varias fuentes reportan suspensiones de cuenta por usar el login de Antigravity desde herramientas de terceros (OpenCode, Claude Code). El harness solo **lee archivos de workflow** (.md) que el usuario genere a mano en Antigravity. Si alguna vez se quiere Gemini dentro del harness: **API key de Gemini**, no OAuth.
- **Remoto/móvil:** el servidor `axum` + WebSocket va **dentro del mismo binario**, apagado por defecto. Costo en la PC: unos pocos MB y CPU casi nula en reposo; el render lo hace el teléfono. Cliente móvil = página web mínima embebida (sin framework pesado), por Tailscale o LAN, con pairing por token/QR.
- **rust-anything** (erkamyaman/rust-anything): útil pero acotado. Uso: `rust-anything analyze` sobre t3code (reporte gratis, sin tokens) para ubicar lógica pura reutilizable, y `record` + `gate` para portar con verificación de comportamiento piezas puras (parseo de diffs, decodificación de eventos de proveedores, reglas de checkpoints). **No** se usa `app front-door`/`lift`: no queremos mantener el server Node de t3code vivo ni portar la UI React. Correr `record` solo con `--sandbox` y sobre una copia.
- Licencia: conservar el aviso MIT de t3code en lo que se porte; no usar nombre ni marca "T3".

## Arquitectura (workspace Cargo)
- `crates/core`: dominio (Proyecto, Hilo, Turno, Mensaje, Aprobación), orquestador por eventos, SQLite (`rusqlite`, WAL).
- `crates/procesos`: lanzar agentes, stdio JSON por líneas, cancelación, matar árbol de procesos (Job Objects en Windows).
- `crates/proveedores`: trait `Proveedor` con capacidades declaradas; `claude`, `acp` (OpenCode).
- `crates/git`: worktree por hilo, diff, checkpoints con refs ocultas, commit/push, PR con `gh`.
- `crates/protocolo`: tipos serde del cable (compartidos UI ↔ server ↔ web móvil).
- `crates/remoto`: axum + WS + auth por token.
- `app/`: binario gpui (UI) que embebe todo lo anterior.
- `web-movil/`: HTML/JS mínimo embebido con `include_dir`.

## Lotes y dependencias
| Lote | Contenido | Depende de | Carril / motor |
|---|---|---|---|
| L0 | Repo privado, workspace Cargo, CI (fmt, clippy, test), `.factory/config.json`, clon de t3code como referencia, `rust-anything analyze`, medición base de RAM de t3code | — | manual + rápido |
| L1 | `core`: modelos + SQLite + log de eventos | L0 | factory2 (Gemini) |
| L2 | `procesos`: runner + Job Objects | L0 | factory2 (Gemini) |
| L3 | Proveedor Claude Code (stream, aprobaciones, cancelar) | L1, L2 | factory (Claude), riesgo ALTO |
| L4 | Proveedor ACP/OpenCode | L1, L2 | factory (Claude) |
| L5 | `git`: worktrees, diff, checkpoints, PR | L0 | factory2 (Gemini) |
| L6 | Shell gpui: ventana, sidebar, temas | L1 | factory2 (Gemini) |
| L7 | Vista de hilo: streaming, markdown, composer, aprobaciones | L3, L6 | factory (Claude) |
| L8 | Vista diff + acciones git | L5, L6 | factory (Claude) |
| L9 | `remoto`: axum WS + token + `protocolo` | L1, L3 | factory (Claude), riesgo ALTO (auth) |
| L10 | Cliente web móvil embebido | L9 | factory2 (Gemini) |
| L11 | Workflows importados (.md de Antigravity) + paso de contexto entre agentes | L7 | factory2 |
| L12 | Orquestador/swarm: subagentes en worktrees paralelos | L7, L5 | factory (Claude) |
| L13 | Medición de RAM vs t3code y optimización | L7 | manual |

Paralelos posibles: L1 ∥ L2 ∥ L5; L3 ∥ L4; L7 ∥ L8.

## Reparto por cuotas (hoy 30-nov = día 0)
Cuota restante: Gemini ~70 % (reinicia día 3), Claude ~60 % (reinicia día 4). Regla: Gemini hace volumen (estructura, boilerplate, UI base); Claude se reserva para spec/approver y los lotes de protocolo y seguridad.
- **Días 0–2 (Gemini al máximo, se pierde lo que sobre el día 3):** L0, luego L1 ∥ L2 ∥ L5 y L6 con factory2. Claude solo verifica builds/diffs (barato).
- **Días 1–3 (Claude, gastar ~45 % y dejar ~15 % de margen):** L3 y L4 con factory 1 (spec Opus, coder Sonnet, revisores Gemini/OpenCode, approver Opus).
- **Día 3 (Gemini reiniciado):** L10 si L9 ya está, si no adelantar L11 (partes sin UI).
- **Día 4+ (ambos reiniciados):** L7 ∥ L8, L9, luego L10, L11, L12 y L13.
Si un lote se queda a medias por cuota: `/factory-pausa`.

## Antigravity sin UI (30-nov)
- Hoy `ag.py` usa `language_server.exe agentapi` contra el daemon que abre la app: por eso hay que tener Antigravity abierto.
- Google publica un CLI oficial, **`agy`**, con modo headless documentado (`agy -p`, usa credenciales en caché tras un login interactivo) y servidor ACP (`agy acp`, el que usan Zed/JetBrains). No está instalado.
- Plan: (a) instalar `agy` y cambiar `ag.py` para llamar `agy -p` (sin la app abierta, menos RAM); (b) en el harness, proveedor opcional `agy` vía el adaptador ACP de L4, **apagado por defecto**. Si un tercero puede lanzar `agy acp` sigue en discusión (no hay respuesta oficial de Google) → el usuario decide al activarlo.
- No se arranca `language_server.exe` a mano sin la app: son internals sin documentar, justo el patrón de los baneos.

## Decisión del usuario (30-nov): solo factory 1
Sin factory2. Todos los lotes van por `/factory` tal cual: Claude hace spec (Opus), código (Sonnet) y approver (Opus); Gemini (Antigravity, vía `ag.py`) solo como revisor (seguridad-alta, delta, desempate). El usuario asume el riesgo de los revisores por Antigravity.
Efecto en cuotas: el código lo pone Claude, así que Claude es el cuello de botella. Días 0–3: L0, L1 ∥ L2, L5 (lotes chicos, riesgo normal) gastando Claude hasta ~45 %; Gemini se gasta en revisiones. Día 4+ (Claude reiniciado): L3, L4, L6, luego el resto en el orden de dependencias.

## Verificación
- Cada lote: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` (comando `test` de `.factory/config.json`).
- L3/L4: prueba de punta a punta con el CLI real (un hilo, un turno, una aprobación, cancelar).
- L6–L8: capturas PNG de la app gpui (claro/oscuro).
- L9/L10: abrir desde el teléfono por Tailscale; token inválido rechazado.
- L13: RAM en reposo y con 1–2 agentes, contra la medición base de L0 (Administrador de tareas / `Get-Process`).

## Fuentes (riesgo Antigravity)
- https://discuss.ai.google.dev/t/account-banned-after-using-opencode-oauth-plugin-appeal-request/130898
- https://flaviocopes.com/google-ai-account-bans/
- https://www.layer3labs.io/guides/antigravity-third-party-tools-ban

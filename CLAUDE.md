# Aether — harness personal de agentes de IA en Rust

Proyecto personal de Luis Mendoza (repo privado `cyuxSz/aether`). Objetivo: un harness tipo t3code, **lo más ligero posible**, en Rust nativo con UI gpui (sin webview), estilo Apple moderno y sencillo.

## Cómo trabajar
- Español en textos visibles; identificadores en inglés o español ASCII, sin acentos.
- Respuestas concisas; no sobredesarrollar. Plan completo y lotes en `docs/plan.md`.
- Todo cambio pasa por `/factory` (factory 1; no factory2). Revisores Gemini vía `agy` headless.
- Antes de cada lote: resumen corto y esperar "ok". Al terminar: qué se probó y qué no.
- No inventar APIs de proveedores: verificar contra la documentación o el CLI real.

## Reglas duras
- **Antigravity no se conecta al harness por OAuth.** Solo se leen archivos de workflow `.md`. Un proveedor `agy acp` opcional queda **apagado por defecto** y lo activa el usuario.
- Secretos solo en `.env` (no versionado).
- Sin `unsafe` salvo justificación en el lote (Job Objects de Windows pueden necesitar `windows-sys`).
- Código portado de t3code: comentario con la ruta de origen y aviso en `NOTICE.md`.

## Arquitectura
Workspace Cargo: `crates/core` (dominio, orquestador por eventos, SQLite), `crates/procesos` (lanzar agentes, stdio, Job Objects), `crates/proveedores` (Claude Code, ACP/OpenCode), `crates/git` (worktrees, diff, checkpoints con refs ocultas), `crates/protocolo` (tipos serde del cable), `crates/remoto` (axum + WS, apagado por defecto), `app/` (binario gpui).
Referencia: t3code `docs/internals/01_architecture.md`, `03_providers.md`, `05_remote.md`.

## Comandos
```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

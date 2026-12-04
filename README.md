# Aether

Harness de escritorio para controlar agentes de código como Claude Code y OpenCode, escrito en Rust nativo con interfaz gpui y enfocado en un bajo consumo de RAM.

## Estado

En desarrollo temprano.

## Estructura del workspace

- `app/`: aplicación de escritorio.
- `crates/core`: núcleo compartido.
- `crates/git`: operaciones con Git.
- `crates/procesos`: gestión de procesos.
- `crates/protocolo`: tipos serde del protocolo entre la app, el servidor remoto y el cliente web.
- `crates/proveedores`: adaptadores de agentes sobre una interfaz común por capacidades.
- `crates/remoto`: servidor HTTP/WebSocket opcional (apagado por defecto).

## Compilar y probar

```bash
cargo build
cargo test --workspace
```

## Licencia

MIT. Ver [LICENSE](LICENSE).

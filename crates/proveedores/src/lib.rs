//! Adaptadores de agentes (Claude Code, OpenCode y agentes ACP) sobre una interfaz común por capacidades.

pub mod acp;
pub mod agente;
pub mod catalogo;
pub mod claude;
mod saneo;

use std::ffi::{OsStr, OsString};

use aether_procesos::Spec;

/// Tope recomendado, en MiB, del heap de V8 (`--max-old-space-size`) para
/// agentes sobre Node.js. Es generoso a propósito: acota fugas sin recortar
/// sesiones largas legítimas.
pub const MAX_OLD_SPACE_MB_RECOMENDADO: u32 = 2048;

/// Nombres de variable iguales (sin distinguir mayúsculas en Windows).
fn mismo_nombre_env(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

/// Añade `--max-old-space-size=<mb>` a `NODE_OPTIONS` sin pisar el valor que ya
/// trae `env` (se toma su última entrada efectiva). Con `None` no toca nada.
pub(crate) fn aplicar_max_old_space(
    env: &[(OsString, OsString)],
    max_mb: Option<u32>,
    spec: Spec,
) -> Spec {
    let Some(mb) = max_mb else {
        return spec;
    };
    const NOMBRE: &str = "NODE_OPTIONS";
    let opcion = format!("--max-old-space-size={mb}");
    let previo = env
        .iter()
        .rev()
        .find(|(k, _)| mismo_nombre_env(k, OsStr::new(NOMBRE)))
        .map(|(_, v)| v);
    let valor = match previo {
        Some(v) => match v.to_str() {
            Some(t) if t.trim().is_empty() => OsString::from(opcion),
            Some(t) => OsString::from(format!("{} {opcion}", t.trim())),
            None => {
                let mut v = v.clone();
                v.push(" ");
                v.push(&opcion);
                v
            }
        },
        None => OsString::from(opcion),
    };
    spec.env(NOMBRE, valor)
}

/// Capacidades declaradas por un proveedor de agentes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacidades {
    /// Soporta solicitudes interactivas de aprobación del host.
    pub aprobaciones: bool,
    /// Emite deltas parciales de contenido durante un turno.
    pub streaming_parcial: bool,
    /// Permite interrumpir el turno activo sin terminar el proceso.
    pub interrupcion_turno: bool,
    /// Permite inyectar un mensaje del usuario en mitad de un turno activo.
    pub steering: bool,
    /// Permite encolar mensajes de seguimiento para despachar al terminar el turno.
    pub follow_up: bool,
    /// Permite reanudar una sesión previa mediante su identificador.
    pub reanudar_sesion: bool,
}

/// Modo de entrega de un mensaje de usuario hacia una sesión.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModoEnvio {
    /// Envía de inmediato si la sesión está libre; si hay un turno activo,
    /// encola el mensaje para despacharlo al recibir el resultado del turno.
    Seguir,
    /// Intenta inyectar el mensaje durante el turno activo (requiere `Capacidades::steering`).
    Dirigir,
}

/// Resultado de solicitar el envío de un mensaje de usuario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EstadoEnvio {
    /// Escrito de inmediato por stdin al subproceso.
    Enviado,
    /// Encolado localmente hasta que termine el turno en curso (posición 1-indexada).
    Encolado { posicion: usize },
}

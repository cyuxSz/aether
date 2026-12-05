//! Adaptadores de agentes (Claude Code, OpenCode y agentes ACP) sobre una interfaz común por capacidades.

pub mod acp;
pub mod agente;
pub mod claude;
mod saneo;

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

//! Adaptador del CLI de Claude Code sobre stdio NDJSON (`stream-json`).

pub mod protocolo;
pub mod sesion;

use crate::Capacidades;

pub use protocolo::{
    BloqueAsistente, BloqueUsuario, ContenidoHerramienta, DecisionAprobacion, DeltaBloque,
    DeltaStream, DenegacionPermiso, DetalleTokensSalida, EventoClaude, EventoStream, HookIniciado,
    HookRespondido, LimiteTasa, MensajeAsistente, MensajeUsuario, PermisoDenegado,
    RespuestaControl, ResultadoTurno, SistemaEstado, SistemaInit, SolicitudAprobacion,
    TokensPensamiento, UsoTokens, codificar_inicializacion, codificar_interrupcion,
    codificar_mensaje_usuario, codificar_respuesta_aprobacion, decodificar_str, decodificar_valor,
};
pub use sesion::{
    ConfigClaude, MAX_APROBACIONES_PENDIENTES, MAX_BYTES_ENTRADA_APROBACION, MAX_COLA_SEGUIMIENTO,
    SesionClaude, construir_spec,
};

/// Errores del adaptador de Claude Code.
#[derive(Debug, thiserror::Error)]
pub enum ErrorClaude {
    #[error("error de E/S con el proceso: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON inválido en el protocolo: {0}")]
    Json(#[from] serde_json::Error),
    #[error("mensaje de protocolo inválido: {0}")]
    Protocolo(String),
    #[error("configuración inválida: {0}")]
    ConfiguracionInvalida(String),
    #[error("entrada inválida: {0}")]
    EntradaInvalida(String),
    #[error("capacidad no soportada: {0}")]
    CapacidadNoSoportada(&'static str),
    #[error("solicitud de aprobación desconocida o ya respondida: {0}")]
    AprobacionDesconocida(String),
    #[error("no hay un turno activo")]
    SinTurnoActivo,
    #[error("la sesión ya terminó")]
    SesionTerminada,
    #[error("cola de seguimiento llena (máximo {maximo})")]
    ColaLlena { maximo: usize },
    #[error("demasiadas aprobaciones pendientes (máximo {maximo})")]
    DemasiadasAprobaciones { maximo: usize },
}

/// Capacidades declaradas por el adaptador de Claude Code.
pub fn capacidades() -> Capacidades {
    Capacidades {
        aprobaciones: true,
        streaming_parcial: true,
        interrupcion_turno: true,
        // La inyección de mensajes a mitad de turno no está verificada en el CLI.
        steering: false,
        follow_up: true,
        reanudar_sesion: true,
    }
}

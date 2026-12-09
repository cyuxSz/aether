//! Interfaz unificada de agentes sobre despacho estático por enum (Claude Code y ACP).

pub mod cuota;
pub mod evento;
pub mod sesion;

use crate::acp::ErrorAcp;
use crate::claude::ErrorClaude;

pub use cuota::{LecturaCuota, detectar_cuota_agotada};
pub use evento::{
    DecisionAgente, EstadoHerramienta, EventoAgente, IdAprobacion, MAX_BYTES_SALIDA_RESUMIDA,
    MENSAJE_DENEGACION_POR_DEFECTO, OpcionesAprobacion, RazonFinTurno, TraductorClaude,
    resolver_decision_acp, resolver_decision_claude, sesion_lista_acp, traducir_acp,
    traducir_claude,
};
pub use sesion::{ConfigAgente, PasoAgente, SesionAgente};

/// Errores de la interfaz unificada de agentes.
#[derive(Debug, thiserror::Error)]
pub enum ErrorAgente {
    #[error("error del adaptador de Claude: {0}")]
    Claude(#[from] ErrorClaude),
    #[error("error del adaptador ACP: {0}")]
    Acp(#[from] ErrorAcp),
    #[error("opción de aprobación no disponible en esta solicitud: {0}")]
    OpcionNoDisponible(&'static str),
    #[error("solicitud de aprobación desconocida o ya respondida: {0}")]
    AprobacionDesconocida(String),
}

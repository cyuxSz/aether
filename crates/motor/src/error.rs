//! Tipos de error del motor de hilos.

use aether_core::almacen::ErrorAlmacen;
use aether_core::orquestador::ErrorDecision;
use aether_proveedores::agente::ErrorAgente;

/// Errores devueltos por las operaciones de `MotorHilo`.
#[derive(Debug, thiserror::Error)]
pub enum ErrorMotor {
    /// Error de persistencia o consistencia del almacén.
    #[error("error del almacén: {0}")]
    Almacen(ErrorAlmacen),
    /// Comando rechazado por las reglas del orquestador del núcleo.
    #[error("decisión rechazada: {0}")]
    Decision(#[from] ErrorDecision),
    /// Error devuelto por la sesión o adaptador del agente.
    #[error("error del agente: {0}")]
    Agente(#[from] ErrorAgente),
    /// Operación incompatible con el estado actual del motor o del hilo.
    #[error("estado inválido: {0}")]
    EstadoInvalido(String),
    /// Error de una operación git del modo worktree.
    #[error("error de git: {0}")]
    Git(#[from] aether_git::GitError),
}

impl From<ErrorAlmacen> for ErrorMotor {
    fn from(err: ErrorAlmacen) -> Self {
        match err {
            ErrorAlmacen::Decision(decision) => Self::Decision(decision),
            otro => Self::Almacen(otro),
        }
    }
}

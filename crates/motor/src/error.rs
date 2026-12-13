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
    /// Falló la preparación del worktree recién creado del hilo.
    #[error("error en la preparación del worktree: {0}")]
    Preparacion(#[from] crate::preparacion::ErrorPreparacion),
    /// La operación falló y, además, no se pudo deshacer lo que ya había hecho en git.
    #[error("{error}; además falló la limpieza: {limpieza}")]
    LimpiezaFallida {
        /// Error original de la operación.
        error: Box<ErrorMotor>,
        /// Error al deshacer los cambios en git.
        limpieza: aether_git::GitError,
    },
}

impl ErrorMotor {
    /// Combina `self` con el error de limpieza, si lo hubo.
    pub(crate) fn con_limpieza(self, limpieza: Result<(), aether_git::GitError>) -> Self {
        match limpieza {
            Ok(()) => self,
            Err(limpieza) => Self::LimpiezaFallida {
                error: Box::new(self),
                limpieza,
            },
        }
    }
}

impl From<ErrorAlmacen> for ErrorMotor {
    fn from(err: ErrorAlmacen) -> Self {
        match err {
            ErrorAlmacen::Decision(decision) => Self::Decision(decision),
            otro => Self::Almacen(otro),
        }
    }
}

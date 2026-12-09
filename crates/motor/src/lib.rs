//! Motor de ejecución que conecta sesiones de agentes con el almacén de eventos del núcleo.

pub mod error;
pub mod motor;
pub mod preparacion;

pub use error::ErrorMotor;
pub use motor::{
    Avance, EventoMotor, MAX_APROBACIONES_EN_ESPERA, MAX_BYTES_BUFER_TEXTO, MotorHilo,
    OpcionesWorktree, PLAZO_INACTIVIDAD_DEFECTO, PLAZO_INACTIVIDAD_MINIMO,
};

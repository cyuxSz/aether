//! Motor de ejecución que conecta sesiones de agentes con el almacén de eventos del núcleo.

pub mod error;
pub mod motor;

pub use error::ErrorMotor;
pub use motor::{EventoMotor, MotorHilo, PLAZO_INACTIVIDAD_DEFECTO, PLAZO_INACTIVIDAD_MINIMO};

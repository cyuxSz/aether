//! Almacén de secretos de Aether: credenciales guardadas en el almacén del
//! sistema operativo y resueltas solo al lanzar procesos hijos.
//!
//! - [`AlmacenSecretos`] es la interfaz común; [`AlmacenSistema`] usa el
//!   almacén del SO y [`AlmacenMemoria`] sirve para pruebas.
//! - [`ReferenciaEnv`] es lo único que se persiste (nombre de variable y
//!   clave); el valor se lee con [`resolver_entorno`] justo antes de lanzar.
//! - [`VistaRemota`] y [`TokensDispositivo`] son lo único que debe recibir
//!   el control remoto: nunca exponen valores.
//!
//! Ningún valor se escribe en disco, logs, `Debug` ni `Display`.

#![forbid(unsafe_code)]

mod almacen;
mod clave;
mod entorno;
mod remoto;
mod secreto;
mod sistema;

pub use almacen::{AlmacenMemoria, AlmacenSecretos};
pub use clave::{
    Ambito, ClaveSecreto, IdProyecto, MAX_BYTES_VALOR, MAX_LARGO_NOMBRE, MAX_SECRETOS_POR_AMBITO,
    NombreSecreto, SERVICIO,
};
pub use entorno::{EntornoSecreto, MAX_LARGO_VARIABLE, ReferenciaEnv, resolver_entorno};
pub use remoto::{
    ConfirmacionLocal, MIN_BYTES_TOKEN, MetadatoSecreto, SolicitudEscritura, TokensDispositivo,
    VistaRemota,
};
pub use secreto::{ErrorSecretos, Resultado, Secreto};
pub use sistema::AlmacenSistema;

//! Catálogo declarativo de agentes y autodetección de sus CLIs.
//!
//! Cada agente se describe como datos (manifiesto JSON incrustado, que un
//! archivo del usuario puede sobrescribir). La detección solo mira metadatos de
//! los binarios candidatos; ejecutar `--version` requiere pedirlo de forma
//! explícita con [`detectar_con_version`].

mod deteccion;
mod manifiesto;

pub use deteccion::{
    AgenteDetectado, EntornoBusqueda, detectar, detectar_con_version, parsear_version,
};
pub use manifiesto::{
    COMODIN_SESION, CapacidadesDeclaradas, Catalogo, MAX_BYTES_ARCHIVO_CATALOGO, Manifiesto,
    Protocolo, Ubicacion,
};

/// Errores al cargar o validar un catálogo.
#[derive(Debug, thiserror::Error)]
pub enum ErrorCatalogo {
    /// El contenido no cumple las reglas de validación.
    #[error("catálogo inválido: {0}")]
    Invalido(String),
    /// Error de lectura del archivo de sobrescritura.
    #[error("error de E/S: {0}")]
    Io(#[from] std::io::Error),
    /// JSON mal formado o con campos desconocidos.
    #[error("JSON inválido: {0}")]
    Json(#[from] serde_json::Error),
}

//! Valor secreto y errores del crate.

use std::fmt;

use zeroize::{Zeroize, Zeroizing};

use crate::clave::MAX_BYTES_VALOR;

/// Errores del almacén. Nunca contienen valores de secretos.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErrorSecretos {
    #[error("nombre inválido: {0}")]
    NombreInvalido(String),
    #[error("valor inválido: {0}")]
    ValorInvalido(&'static str),
    #[error("secreto no encontrado: {0}")]
    NoEncontrado(String),
    #[error("el ámbito alcanzó el máximo de secretos")]
    AmbitoLleno,
    #[error("el secreto ya existe: {0}")]
    YaExiste(String),
    #[error("almacén de secretos no disponible: {0}")]
    NoDisponible(String),
    #[error("operación no permitida: {0}")]
    Prohibido(&'static str),
    #[error("error del almacén de secretos: {0}")]
    Almacen(String),
}

pub type Resultado<T> = Result<T, ErrorSecretos>;

/// Valor secreto en memoria. Se borra (`zeroize`) al soltarse.
///
/// No implementa `Clone`, `Display` ni `Serialize`; `Debug` lo redacta.
/// Para leerlo hay que pedirlo explícitamente con [`Secreto::exponer`].
pub struct Secreto(Zeroizing<String>);

impl Secreto {
    /// Valida y envuelve un valor: no vacío, sin NUL y como mucho
    /// [`MAX_BYTES_VALOR`] bytes. Si se rechaza, el texto también se borra.
    pub fn nuevo(valor: impl Into<String>) -> Resultado<Self> {
        let valor = Zeroizing::new(valor.into());
        if valor.is_empty() {
            return Err(ErrorSecretos::ValorInvalido("el valor está vacío"));
        }
        if valor.len() > MAX_BYTES_VALOR {
            return Err(ErrorSecretos::ValorInvalido(
                "el valor supera el tamaño máximo",
            ));
        }
        if valor.contains('\0') {
            return Err(ErrorSecretos::ValorInvalido(
                "el valor contiene un carácter NUL",
            ));
        }
        Ok(Self(valor))
    }

    /// Crea un secreto a partir de bytes UTF-8, borrándolos si no lo son.
    pub(crate) fn desde_bytes(bytes: Vec<u8>) -> Resultado<Self> {
        match String::from_utf8(bytes) {
            Ok(s) => Self::nuevo(s),
            Err(e) => {
                let mut b = e.into_bytes();
                b.zeroize();
                Err(ErrorSecretos::ValorInvalido(
                    "el valor guardado no es UTF-8",
                ))
            }
        }
    }

    /// Copia independiente, también borrable. Solo para uso interno.
    pub(crate) fn duplicar(&self) -> Self {
        Self(Zeroizing::new(self.0.as_str().to_owned()))
    }

    /// Acceso explícito al valor.
    pub fn exponer(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secreto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secreto(<redactado>)")
    }
}

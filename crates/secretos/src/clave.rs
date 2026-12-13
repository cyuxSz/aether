//! Nombres, ámbitos y claves de los secretos.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::secreto::ErrorSecretos;

/// Servicio bajo el que se guardan todas las entradas en el almacén del SO.
pub const SERVICIO: &str = "aether";

/// Tamaño máximo de un valor en bytes UTF-8. Portable: el almacén de
/// Windows limita cada entrada a 2560 bytes.
pub const MAX_BYTES_VALOR: usize = 2048;

/// Máximo de secretos por ámbito. El índice de nombres de un ámbito
/// (32 × 65 bytes) cabe en una sola entrada del almacén.
pub const MAX_SECRETOS_POR_AMBITO: usize = 32;

/// Longitud máxima de un nombre de secreto o de un id de proyecto.
pub const MAX_LARGO_NOMBRE: usize = 64;

/// `[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}`.
fn identificador_valido(s: &str) -> bool {
    let b = s.as_bytes();
    let Some((&primero, resto)) = b.split_first() else {
        return false;
    };
    b.len() <= MAX_LARGO_NOMBRE
        && (primero.is_ascii_alphanumeric() || primero == b'_')
        && resto
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// Describe un texto rechazado sin volcarlo entero.
pub(crate) fn describir_rechazo(que: &str, s: &str) -> ErrorSecretos {
    const MAX: usize = 80;
    let mut corto: String = s.chars().take(MAX).collect();
    if corto.len() < s.len() {
        corto.push('…');
    }
    ErrorSecretos::NombreInvalido(format!("{que} {corto:?}"))
}

/// Nombre de un secreto dentro de su ámbito.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NombreSecreto(String);

impl NombreSecreto {
    pub fn new(s: &str) -> Result<Self, ErrorSecretos> {
        if identificador_valido(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(describir_rechazo("nombre de secreto", s))
        }
    }

    pub fn como_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for NombreSecreto {
    type Error = ErrorSecretos;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(&s)
    }
}

impl From<NombreSecreto> for String {
    fn from(n: NombreSecreto) -> Self {
        n.0
    }
}

impl fmt::Display for NombreSecreto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Identificador de un proyecto (mismas reglas que [`NombreSecreto`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct IdProyecto(String);

impl IdProyecto {
    pub fn new(s: &str) -> Result<Self, ErrorSecretos> {
        if identificador_valido(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(describir_rechazo("id de proyecto", s))
        }
    }

    pub fn como_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for IdProyecto {
    type Error = ErrorSecretos;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(&s)
    }
}

impl From<IdProyecto> for String {
    fn from(n: IdProyecto) -> Self {
        n.0
    }
}

/// Espacio de nombres de un secreto.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ambito {
    /// Secretos disponibles para cualquier proyecto.
    Global,
    /// Secretos de un proyecto concreto.
    Proyecto(IdProyecto),
    /// Reservado a los tokens de los dispositivos emparejados.
    Dispositivos,
}

impl Ambito {
    /// Prefijo del ámbito en la clave textual (sin la barra).
    pub(crate) fn prefijo(&self) -> String {
        match self {
            Ambito::Global => "global".to_owned(),
            Ambito::Proyecto(id) => format!("proyecto:{}", id.como_str()),
            Ambito::Dispositivos => "dispositivo".to_owned(),
        }
    }

    fn desde_prefijo(p: &str) -> Option<Self> {
        match p {
            "global" => Some(Ambito::Global),
            "dispositivo" => Some(Ambito::Dispositivos),
            _ => {
                let id = p.strip_prefix("proyecto:")?;
                IdProyecto::new(id).ok().map(Ambito::Proyecto)
            }
        }
    }
}

/// Clave completa de un secreto: ámbito + nombre.
///
/// En texto: `global/<nombre>`, `proyecto:<id>/<nombre>` o
/// `dispositivo/<nombre>`. Es el usuario de la entrada en el almacén del SO.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ClaveSecreto {
    ambito: Ambito,
    nombre: NombreSecreto,
}

impl ClaveSecreto {
    pub fn new(ambito: Ambito, nombre: NombreSecreto) -> Self {
        Self { ambito, nombre }
    }

    pub fn ambito(&self) -> &Ambito {
        &self.ambito
    }

    pub fn nombre(&self) -> &NombreSecreto {
        &self.nombre
    }

    pub fn como_texto(&self) -> String {
        format!("{}/{}", self.ambito.prefijo(), self.nombre.como_str())
    }

    /// Inverso exacto de [`ClaveSecreto::como_texto`].
    pub fn desde_texto(s: &str) -> Result<Self, ErrorSecretos> {
        let invalida = || describir_rechazo("clave de secreto", s);
        let (prefijo, nombre) = s.split_once('/').ok_or_else(invalida)?;
        let ambito = Ambito::desde_prefijo(prefijo).ok_or_else(invalida)?;
        let nombre = NombreSecreto::new(nombre).map_err(|_| invalida())?;
        Ok(Self { ambito, nombre })
    }
}

impl TryFrom<String> for ClaveSecreto {
    type Error = ErrorSecretos;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::desde_texto(&s)
    }
}

impl From<ClaveSecreto> for String {
    fn from(c: ClaveSecreto) -> Self {
        c.como_texto()
    }
}

impl fmt::Display for ClaveSecreto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.como_texto())
    }
}

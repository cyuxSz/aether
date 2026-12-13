//! Inyección de secretos en el entorno de procesos hijos.

use std::fmt;

use aether_procesos::Spec;
use serde::{Deserialize, Serialize};

use crate::almacen::AlmacenSecretos;
use crate::clave::{Ambito, ClaveSecreto, describir_rechazo};
use crate::secreto::{ErrorSecretos, Resultado, Secreto};

/// Longitud máxima del nombre de una variable de entorno.
pub const MAX_LARGO_VARIABLE: usize = 128;

/// `[A-Za-z_][A-Za-z0-9_]*`, hasta [`MAX_LARGO_VARIABLE`].
fn variable_valida(v: &str) -> bool {
    let b = v.as_bytes();
    let Some((&primero, resto)) = b.split_first() else {
        return false;
    };
    b.len() <= MAX_LARGO_VARIABLE
        && (primero.is_ascii_alphabetic() || primero == b'_')
        && resto
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

fn validar_variable(v: &str) -> Resultado<()> {
    if variable_valida(v) {
        Ok(())
    } else {
        Err(describir_rechazo("variable de entorno", v))
    }
}

/// Lo que se persiste de un secreto inyectado: el nombre de la variable y
/// la clave en el almacén. Nunca el valor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReferenciaCruda")]
pub struct ReferenciaEnv {
    pub variable: String,
    pub clave: ClaveSecreto,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenciaCruda {
    variable: String,
    clave: ClaveSecreto,
}

impl TryFrom<ReferenciaCruda> for ReferenciaEnv {
    type Error = ErrorSecretos;

    fn try_from(r: ReferenciaCruda) -> Result<Self, Self::Error> {
        Self::new(r.variable, r.clave)
    }
}

impl ReferenciaEnv {
    pub fn new(variable: impl Into<String>, clave: ClaveSecreto) -> Resultado<Self> {
        let variable = variable.into();
        validar_variable(&variable)?;
        Ok(Self { variable, clave })
    }
}

/// Variables con sus valores, listas para aplicarse a un [`Spec`].
///
/// No implementa `Clone`, `Display` ni `Serialize`; `Debug` solo muestra
/// los nombres de las variables. Los valores se borran al soltarlo.
pub struct EntornoSecreto {
    pares: Vec<(String, Secreto)>,
}

impl EntornoSecreto {
    /// Nombres de las variables, en el orden de las referencias.
    pub fn variables(&self) -> Vec<&str> {
        self.pares.iter().map(|(v, _)| v.as_str()).collect()
    }

    /// Pone las variables en el entorno del proceso a lanzar.
    ///
    /// Limitación: `Spec` guarda una copia del valor en un `OsString` que no
    /// se puede borrar y el SO lo copia al bloque de entorno del hijo. Esa
    /// copia vive hasta que se lanza (y se suelta) el `Spec`.
    pub fn aplicar(self, spec: Spec) -> Spec {
        self.pares.iter().fold(spec, |s, (variable, valor)| {
            s.env(variable, valor.exponer())
        })
    }
}

impl fmt::Debug for EntornoSecreto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntornoSecreto")
            .field("variables", &self.variables())
            .finish()
    }
}

fn misma_variable(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Lee del almacén los valores de todas las referencias, o falla sin
/// devolver ninguno. Rechaza variables repetidas y tokens de dispositivo.
pub fn resolver_entorno(
    almacen: &dyn AlmacenSecretos,
    refs: &[ReferenciaEnv],
) -> Resultado<EntornoSecreto> {
    for (i, r) in refs.iter().enumerate() {
        validar_variable(&r.variable)?;
        if matches!(r.clave.ambito(), Ambito::Dispositivos) {
            return Err(ErrorSecretos::Prohibido(
                "los tokens de dispositivo no se inyectan en procesos",
            ));
        }
        if refs[..i]
            .iter()
            .any(|o| misma_variable(&o.variable, &r.variable))
        {
            return Err(ErrorSecretos::NombreInvalido(format!(
                "variable de entorno repetida {:?}",
                r.variable
            )));
        }
    }
    let mut pares = Vec::with_capacity(refs.len());
    for r in refs {
        let valor = almacen.leer_valor(&r.clave)?;
        pares.push((r.variable.clone(), valor));
    }
    Ok(EntornoSecreto { pares })
}

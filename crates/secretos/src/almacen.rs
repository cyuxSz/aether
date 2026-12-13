//! Interfaz común de los almacenes y backend en memoria.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::clave::{Ambito, ClaveSecreto, MAX_SECRETOS_POR_AMBITO, NombreSecreto};
use crate::secreto::{ErrorSecretos, Resultado, Secreto};

/// Almacén de secretos. Es object-safe: se usa como `&dyn AlmacenSecretos`.
pub trait AlmacenSecretos: Send + Sync {
    /// Guarda (o sobrescribe) un secreto. Falla con
    /// [`ErrorSecretos::AmbitoLleno`] si el ámbito ya tiene
    /// [`MAX_SECRETOS_POR_AMBITO`] secretos y la clave es nueva.
    fn guardar(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()>;

    /// Crea un secreto solo si no existe; nunca sobrescribe. Falla con
    /// [`ErrorSecretos::YaExiste`] (con la clave en texto) si ya existe y
    /// con [`ErrorSecretos::AmbitoLleno`] si no cabe. La comprobación y la
    /// escritura son atómicas respecto a las demás operaciones del almacén.
    fn crear(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()>;

    /// Lee el valor. Solo para uso local (nunca desde el control remoto).
    fn leer_valor(&self, clave: &ClaveSecreto) -> Resultado<Secreto>;

    /// Borra el secreto. Devuelve `false` si no existía.
    fn borrar(&self, clave: &ClaveSecreto) -> Resultado<bool>;

    /// Nombres de los secretos del ámbito, ordenados. Nunca valores.
    fn listar(&self, ambito: &Ambito) -> Resultado<Vec<NombreSecreto>>;

    /// `true` si el secreto existe.
    fn existe(&self, clave: &ClaveSecreto) -> Resultado<bool> {
        match self.leer_valor(clave) {
            Ok(_) => Ok(true),
            Err(ErrorSecretos::NoEncontrado(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

type Tabla = BTreeMap<Ambito, BTreeMap<NombreSecreto, Secreto>>;

/// Almacén en memoria del proceso, para pruebas. Se pierde al soltarlo y
/// los valores se borran de memoria.
#[derive(Default)]
pub struct AlmacenMemoria {
    tabla: Mutex<Tabla>,
}

impl AlmacenMemoria {
    pub fn new() -> Self {
        Self::default()
    }

    fn tabla(&self) -> std::sync::MutexGuard<'_, Tabla> {
        self.tabla.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl std::fmt::Debug for AlmacenMemoria {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AlmacenMemoria")
    }
}

impl AlmacenSecretos for AlmacenMemoria {
    fn guardar(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()> {
        let mut t = self.tabla();
        let ambito = t.entry(clave.ambito().clone()).or_default();
        if !ambito.contains_key(clave.nombre()) && ambito.len() >= MAX_SECRETOS_POR_AMBITO {
            return Err(ErrorSecretos::AmbitoLleno);
        }
        ambito.insert(clave.nombre().clone(), valor.duplicar());
        Ok(())
    }

    fn crear(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()> {
        let mut t = self.tabla();
        let ambito = t.entry(clave.ambito().clone()).or_default();
        if ambito.contains_key(clave.nombre()) {
            return Err(ErrorSecretos::YaExiste(clave.como_texto()));
        }
        if ambito.len() >= MAX_SECRETOS_POR_AMBITO {
            return Err(ErrorSecretos::AmbitoLleno);
        }
        ambito.insert(clave.nombre().clone(), valor.duplicar());
        Ok(())
    }

    fn leer_valor(&self, clave: &ClaveSecreto) -> Resultado<Secreto> {
        self.tabla()
            .get(clave.ambito())
            .and_then(|a| a.get(clave.nombre()))
            .map(Secreto::duplicar)
            .ok_or_else(|| ErrorSecretos::NoEncontrado(clave.como_texto()))
    }

    fn borrar(&self, clave: &ClaveSecreto) -> Resultado<bool> {
        let mut t = self.tabla();
        let Some(ambito) = t.get_mut(clave.ambito()) else {
            return Ok(false);
        };
        let habia = ambito.remove(clave.nombre()).is_some();
        if ambito.is_empty() {
            t.remove(clave.ambito());
        }
        Ok(habia)
    }

    fn listar(&self, ambito: &Ambito) -> Resultado<Vec<NombreSecreto>> {
        Ok(self
            .tabla()
            .get(ambito)
            .map(|a| a.keys().cloned().collect())
            .unwrap_or_default())
    }

    fn existe(&self, clave: &ClaveSecreto) -> Resultado<bool> {
        Ok(self
            .tabla()
            .get(clave.ambito())
            .is_some_and(|a| a.contains_key(clave.nombre())))
    }
}

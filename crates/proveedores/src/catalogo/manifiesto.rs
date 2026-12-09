//! Manifiestos de agentes: modelo serde, validación estricta y `Catalogo`.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

use serde::Deserialize;

use super::ErrorCatalogo;
use crate::Capacidades;

/// Tamaño máximo del archivo de sobrescritura (256 KiB).
pub const MAX_BYTES_ARCHIVO_CATALOGO: usize = 256 * 1024;

/// Marcador del identificador de sesión en `argumentos_reanudar`.
pub const COMODIN_SESION: &str = "{sesion}";

const MAX_MANIFIESTOS: usize = 64;
const MAX_EJECUTABLES: usize = 8;
const BASES_PERMITIDAS: [&str; 5] = [
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMFILES",
    "USERPROFILE",
    "HOME",
];

const INTEGRADOS: &str = include_str!("integrados.json");

/// Protocolo con el que se conversa con el agente.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocolo {
    /// Líneas JSON por stdin/stdout (Claude Code).
    StreamJson,
    /// Agent Client Protocol.
    Acp,
}

/// Capacidades tal como se declaran en un manifiesto.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapacidadesDeclaradas {
    pub aprobaciones: bool,
    pub streaming_parcial: bool,
    pub interrupcion_turno: bool,
    pub steering: bool,
    pub follow_up: bool,
    pub reanudar_sesion: bool,
}

impl From<CapacidadesDeclaradas> for Capacidades {
    fn from(c: CapacidadesDeclaradas) -> Self {
        Capacidades {
            aprobaciones: c.aprobaciones,
            streaming_parcial: c.streaming_parcial,
            interrupcion_turno: c.interrupcion_turno,
            steering: c.steering,
            follow_up: c.follow_up,
            reanudar_sesion: c.reanudar_sesion,
        }
    }
}

/// Ubicación conocida: una variable base del sistema más segmentos de ruta.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ubicacion {
    pub base: String,
    pub ruta: Vec<String>,
}

/// Descripción declarativa de un agente.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifiesto {
    pub id: String,
    pub nombre: String,
    pub ejecutables: Vec<String>,
    pub protocolo: Protocolo,
    #[serde(default)]
    pub argumentos: Vec<String>,
    #[serde(default)]
    pub argumentos_reanudar: Option<Vec<String>>,
    #[serde(default)]
    pub argumentos_version: Option<Vec<String>>,
    #[serde(default)]
    pub ubicaciones: Vec<Ubicacion>,
    pub capacidades: CapacidadesDeclaradas,
}

impl Manifiesto {
    /// Argumentos de reanudación con `{sesion}` sustituido por `id_sesion`.
    pub fn argumentos_reanudacion(&self, id_sesion: &str) -> Result<Vec<String>, ErrorCatalogo> {
        let plantilla = self.argumentos_reanudar.as_ref().ok_or_else(|| {
            ErrorCatalogo::Invalido(format!("el agente {} no admite reanudar", self.id))
        })?;
        if !id_sesion_valido(id_sesion) {
            return Err(ErrorCatalogo::Invalido(
                "identificador de sesión no válido".to_owned(),
            ));
        }
        Ok(plantilla
            .iter()
            .map(|a| {
                if a == COMODIN_SESION {
                    id_sesion.to_owned()
                } else {
                    a.clone()
                }
            })
            .collect())
    }

    fn validar(&self) -> Result<(), ErrorCatalogo> {
        let inv = |m: String| {
            Err(ErrorCatalogo::Invalido(format!(
                "agente {:?}: {m}",
                self.id
            )))
        };

        let mut chars = self.id.chars();
        let id_ok = self.id.len() <= 32
            && chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id_ok {
            return inv("id no válido".to_owned());
        }

        if self.nombre.trim().is_empty()
            || self.nombre.chars().count() > 64
            || self.nombre.chars().any(char::is_control)
        {
            return inv("nombre visible no válido".to_owned());
        }

        if self.ejecutables.is_empty() || self.ejecutables.len() > MAX_EJECUTABLES {
            return inv("número de ejecutables no válido".to_owned());
        }
        if let Some(e) = self.ejecutables.iter().find(|e| !segmento_valido(e)) {
            return inv(format!("ejecutable no válido: {e:?}"));
        }

        for lista in [Some(&self.argumentos), self.argumentos_version.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(a) = lista.iter().find(|a| !argumento_valido(a)) {
                return inv(format!("argumento no válido: {a:?}"));
            }
        }
        if self
            .argumentos_version
            .as_ref()
            .is_some_and(|v| v.is_empty())
        {
            return inv("argumentos_version vacío".to_owned());
        }
        if let Some(r) = &self.argumentos_reanudar {
            let mut marcadores = 0;
            for a in r {
                if a == COMODIN_SESION {
                    marcadores += 1;
                } else if !argumento_valido(a) {
                    return inv(format!("argumento de reanudación no válido: {a:?}"));
                }
            }
            if marcadores != 1 {
                return inv("argumentos_reanudar exige {sesion} exactamente una vez".to_owned());
            }
        }

        for u in &self.ubicaciones {
            if !BASES_PERMITIDAS.contains(&u.base.as_str()) {
                return inv(format!("base de ubicación no permitida: {:?}", u.base));
            }
            if u.ruta.is_empty() || u.ruta.iter().any(|s| !segmento_valido(s)) {
                return inv("segmento de ubicación no válido".to_owned());
            }
        }
        Ok(())
    }
}

/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$` sin `..`.
fn segmento_valido(s: &str) -> bool {
    let mut it = s.chars();
    s.len() <= 64
        && it.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && it.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !s.contains("..")
}

/// ASCII alfanumérico y `-_.=:/+@,`, no vacío.
fn argumento_valido(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '=' | ':' | '/' | '+' | '@' | ',')
        })
}

/// `^[A-Za-z0-9_][A-Za-z0-9_-]{0,127}$`.
fn id_sesion_valido(s: &str) -> bool {
    let mut it = s.chars();
    s.len() <= 128
        && it
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && it.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raiz {
    agentes: Vec<Manifiesto>,
}

/// Conjunto ordenado de manifiestos válidos con ids únicos.
#[derive(Debug, Clone)]
pub struct Catalogo {
    agentes: Vec<Manifiesto>,
}

impl Catalogo {
    /// Catálogo incrustado en el binario; no hace E/S.
    pub fn integrado() -> Result<Catalogo, ErrorCatalogo> {
        Self::desde_json(INTEGRADOS)
    }

    /// Parsea y valida un catálogo completo.
    pub fn desde_json(texto: &str) -> Result<Catalogo, ErrorCatalogo> {
        let raiz: Raiz = serde_json::from_str(texto)?;
        validar_conjunto(&raiz.agentes)?;
        Ok(Catalogo {
            agentes: raiz.agentes,
        })
    }

    /// Aplica el archivo del usuario: reemplaza por id y añade los nuevos al final.
    pub fn con_sobrescritura(self, ruta: &Path) -> Result<Catalogo, ErrorCatalogo> {
        if !ruta.is_absolute() {
            return Err(ErrorCatalogo::Invalido(
                "la ruta de sobrescritura debe ser absoluta".to_owned(),
            ));
        }
        let archivo = std::fs::File::open(ruta)?;
        let mut bytes = Vec::new();
        archivo
            .take(MAX_BYTES_ARCHIVO_CATALOGO as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES_ARCHIVO_CATALOGO {
            return Err(ErrorCatalogo::Invalido(
                "el archivo de sobrescritura es demasiado grande".to_owned(),
            ));
        }
        let texto = String::from_utf8(bytes).map_err(|_| {
            ErrorCatalogo::Invalido("el archivo de sobrescritura no es UTF-8".to_owned())
        })?;
        let nuevo = Catalogo::desde_json(&texto)?;

        let mut agentes = self.agentes;
        for m in nuevo.agentes {
            match agentes.iter().position(|a| a.id == m.id) {
                Some(i) => agentes[i] = m,
                None => agentes.push(m),
            }
        }
        if agentes.len() > MAX_MANIFIESTOS {
            return Err(ErrorCatalogo::Invalido(
                "demasiados manifiestos en el catálogo".to_owned(),
            ));
        }
        Ok(Catalogo { agentes })
    }

    pub fn agentes(&self) -> &[Manifiesto] {
        &self.agentes
    }

    pub fn obtener(&self, id: &str) -> Option<&Manifiesto> {
        self.agentes.iter().find(|m| m.id == id)
    }
}

fn validar_conjunto(agentes: &[Manifiesto]) -> Result<(), ErrorCatalogo> {
    if agentes.len() > MAX_MANIFIESTOS {
        return Err(ErrorCatalogo::Invalido(
            "demasiados manifiestos en el catálogo".to_owned(),
        ));
    }
    let mut vistos = HashSet::new();
    for m in agentes {
        m.validar()?;
        if !vistos.insert(m.id.as_str()) {
            return Err(ErrorCatalogo::Invalido(format!("id duplicado: {:?}", m.id)));
        }
    }
    Ok(())
}

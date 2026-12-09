use std::ffi::OsString;
use std::path::PathBuf;

use crate::comando::{bytes_a_ruta, git_bytes};
use crate::error::GitError;
use crate::worktree::Repo;

/// Una línea de `git status --porcelain=v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntradaEstado {
    pub indice: char,
    pub arbol: char,
    pub ruta: PathBuf,
    /// Ruta de origen en renombres y copias.
    pub origen: Option<PathBuf>,
}

/// Argumentos de una consulta de estado que no toma bloqueos opcionales: no reescribe el
/// índice del usuario al refrescarlo.
pub fn argumentos_estado() -> Vec<OsString> {
    [
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

pub fn parsear_estado(salida: &[u8]) -> Result<Vec<EntradaEstado>, GitError> {
    let mut campos = salida.split(|b| *b == 0);
    let mut entradas = Vec::new();
    while let Some(campo) = campos.next() {
        if campo.is_empty() && entradas.is_empty() && salida.is_empty() {
            break;
        }
        if campo.is_empty() {
            // Terminador final tras el último campo.
            continue;
        }
        if campo.len() < 4 || campo[2] != b' ' {
            return Err(GitError::Salida(format!(
                "entrada de estado malformada: {}",
                String::from_utf8_lossy(campo)
            )));
        }
        let (x, y) = (campo[0] as char, campo[1] as char);
        let ruta = bytes_a_ruta(&campo[3..])?;
        let origen = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            match campos.next() {
                Some(o) if !o.is_empty() => Some(bytes_a_ruta(o)?),
                _ => {
                    return Err(GitError::Salida(format!(
                        "renombre sin origen: {}",
                        ruta.display()
                    )));
                }
            }
        } else {
            None
        };
        entradas.push(EntradaEstado {
            indice: x,
            arbol: y,
            ruta,
            origen,
        });
    }
    Ok(entradas)
}

impl Repo {
    /// Estado del árbol de trabajo en solo lectura (sin refrescar el índice en disco).
    pub fn estado(&self) -> Result<Vec<EntradaEstado>, GitError> {
        let salida = git_bytes(&self.raiz, &argumentos_estado())?;
        parsear_estado(&salida)
    }
}

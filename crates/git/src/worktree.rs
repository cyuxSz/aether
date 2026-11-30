use std::path::{Path, PathBuf};

use crate::comando::{args, git};
use crate::error::GitError;
use crate::validar::{validar_base, validar_rama, validar_ruta};

/// Un repositorio abierto (raíz del árbol de trabajo).
#[derive(Debug, Clone)]
pub struct Repo {
    pub(crate) raiz: PathBuf,
}

/// Un worktree de git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub ruta: PathBuf,
    pub head: Option<String>,
    /// Rama sin el prefijo `refs/heads/`.
    pub rama: Option<String>,
}

impl Repo {
    /// Abre el repo que contiene `ruta`; falla si no es un repo.
    pub fn abrir(ruta: impl AsRef<Path>) -> Result<Repo, GitError> {
        let salida = git(ruta.as_ref(), &args!["rev-parse", "--show-toplevel"])?;
        let top = salida.trim();
        if top.is_empty() {
            return Err(GitError::Salida("rev-parse sin raíz".into()));
        }
        Ok(Repo {
            raiz: PathBuf::from(top),
        })
    }

    pub fn raiz(&self) -> &Path {
        &self.raiz
    }

    /// Crea la rama nueva `rama` desde `base` en un worktree en `ruta`.
    pub fn crear_worktree(
        &self,
        rama: &str,
        base: &str,
        ruta: &Path,
    ) -> Result<Worktree, GitError> {
        validar_rama(rama)?;
        validar_base(base)?;
        validar_ruta(ruta)?;
        git(
            &self.raiz,
            &args!["worktree", "add", "-b", rama, "--", ruta, base],
        )?;
        let head = git(ruta, &args!["rev-parse", "HEAD"])?.trim().to_string();
        Ok(Worktree {
            ruta: ruta.to_path_buf(),
            head: Some(head),
            rama: Some(rama.to_string()),
        })
    }

    pub fn listar_worktrees(&self) -> Result<Vec<Worktree>, GitError> {
        let salida = git(&self.raiz, &args!["worktree", "list", "--porcelain"])?;
        Ok(parsear_porcelain(&salida))
    }

    /// Elimina el worktree; sin `forzar` falla si hay cambios.
    pub fn eliminar_worktree(&self, ruta: &Path, forzar: bool) -> Result<(), GitError> {
        validar_ruta(ruta)?;
        let mut a = Vec::from(args!["worktree", "remove"]);
        if forzar {
            a.extend(args!["--force"]);
        }
        a.extend(args!["--", ruta]);
        git(&self.raiz, &a)?;
        Ok(())
    }
}

fn parsear_porcelain(texto: &str) -> Vec<Worktree> {
    let mut lista = Vec::new();
    let mut actual: Option<Worktree> = None;
    for linea in texto.lines() {
        if let Some(r) = linea.strip_prefix("worktree ") {
            lista.extend(actual.take());
            actual = Some(Worktree {
                ruta: PathBuf::from(r),
                head: None,
                rama: None,
            });
        } else if let Some(w) = actual.as_mut() {
            if let Some(h) = linea.strip_prefix("HEAD ") {
                w.head = Some(h.to_string());
            } else if let Some(b) = linea.strip_prefix("branch ") {
                w.rama = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        }
    }
    lista.extend(actual);
    lista
}

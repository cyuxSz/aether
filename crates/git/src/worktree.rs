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

/// Quita un `\n` final y, después, un `\r` inmediatamente anterior; no toca otros espacios.
fn quitar_fin_de_linea(s: &str) -> &str {
    s.strip_suffix('\n')
        .map(|t| t.strip_suffix('\r').unwrap_or(t))
        .unwrap_or(s)
}

impl Repo {
    /// Abre el repo que contiene `ruta`; falla si no es un repo.
    pub fn abrir(ruta: impl AsRef<Path>) -> Result<Repo, GitError> {
        let salida = git(ruta.as_ref(), &args!["rev-parse", "--show-toplevel"])?;
        // Solo el terminador de línea: los espacios al borde pueden ser parte de la ruta.
        let top = quitar_fin_de_linea(&salida);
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
        // Una sola resolución contra la raíz: git corre en `self.raiz`, así que una ruta
        // relativa se interpreta desde ahí, no desde el cwd del proceso.
        let ruta = self.raiz.join(ruta);
        git(
            &self.raiz,
            &args!["worktree", "add", "-b", rama, "--", &ruta, base],
        )?;
        let head = git(&ruta, &args!["rev-parse", "HEAD"])?.trim().to_string();
        Ok(Worktree {
            ruta,
            head: Some(head),
            rama: Some(rama.to_string()),
        })
    }

    pub fn listar_worktrees(&self) -> Result<Vec<Worktree>, GitError> {
        let salida = git(&self.raiz, &args!["worktree", "list", "--porcelain", "-z"]).map_err(
            |e| match e {
                // Uso incorrecto (código 129): git anterior a 2.36 no conoce `-z` aquí.
                GitError::Comando {
                    codigo: Some(129), ..
                } => GitError::Salida(
                    "`git worktree list -z` requiere git >= 2.36; actualiza git".into(),
                ),
                otro => otro,
            },
        )?;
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

/// Parsea `worktree list --porcelain -z`: campos terminados en NUL, registros separados
/// por un campo vacío.
fn parsear_porcelain(texto: &str) -> Vec<Worktree> {
    let mut lista = Vec::new();
    let mut actual: Option<Worktree> = None;
    for campo in texto.split('\0') {
        if let Some(r) = campo.strip_prefix("worktree ") {
            lista.extend(actual.take());
            actual = Some(Worktree {
                ruta: PathBuf::from(r),
                head: None,
                rama: None,
            });
        } else if let Some(w) = actual.as_mut() {
            if let Some(h) = campo.strip_prefix("HEAD ") {
                w.head = Some(h.to_string());
            } else if let Some(b) = campo.strip_prefix("branch ") {
                w.rama = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        }
    }
    lista.extend(actual);
    lista
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn quitar_fin_de_linea_solo_quita_el_terminador() {
        assert_eq!(quitar_fin_de_linea("a\n"), "a");
        assert_eq!(quitar_fin_de_linea("a\r\n"), "a");
        assert_eq!(quitar_fin_de_linea("a \n"), "a ");
        assert_eq!(quitar_fin_de_linea("a"), "a");
    }

    #[test]
    fn porcelain_nul_conserva_saltos_y_espacios_en_rutas() {
        let t = "worktree /a/con\nsalto \0HEAD abc\0branch refs/heads/main\0\0worktree /b\0HEAD def\0detached\0\0";
        let l = parsear_porcelain(t);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].ruta, PathBuf::from("/a/con\nsalto "));
        assert_eq!(l[0].rama.as_deref(), Some("main"));
        assert_eq!(l[1].head.as_deref(), Some("def"));
        assert_eq!(l[1].rama, None);
    }
}

use std::path::{Path, PathBuf};

use crate::comando::{args, bytes_a_ruta, git, git_bytes};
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
fn quitar_fin_de_linea(s: &[u8]) -> &[u8] {
    s.strip_suffix(b"\n")
        .map(|t| t.strip_suffix(b"\r").unwrap_or(t))
        .unwrap_or(s)
}

impl Repo {
    /// Abre el repo que contiene `ruta`; falla si no es un repo.
    pub fn abrir(ruta: impl AsRef<Path>) -> Result<Repo, GitError> {
        let salida = git_bytes(ruta.as_ref(), &args!["rev-parse", "--show-toplevel"])?;
        // Solo el terminador de línea: los espacios al borde pueden ser parte de la ruta.
        let top = quitar_fin_de_linea(&salida);
        if top.is_empty() {
            return Err(GitError::Salida("rev-parse sin raíz".into()));
        }
        Ok(Repo {
            raiz: bytes_a_ruta(top)?,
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
        let salida = git_bytes(&self.raiz, &args!["worktree", "list", "--porcelain", "-z"])
            .map_err(|e| match e {
                // Uso incorrecto (código 129): git anterior a 2.36 no conoce `-z` aquí.
                GitError::Comando {
                    codigo: Some(129), ..
                } => GitError::Salida(
                    "`git worktree list -z` requiere git >= 2.36; actualiza git".into(),
                ),
                otro => otro,
            })?;
        parsear_porcelain(&salida)
    }

    /// Elimina el worktree; sin `forzar` falla si hay cambios.
    ///
    /// Atención: con `forzar = true` se descartan los cambios sin confirmar del worktree
    /// (incluidos archivos sin seguimiento) y no se pueden recuperar; el llamador debe
    /// pedir confirmación al usuario antes.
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

    /// Borra la rama local `rama` aunque no esté fusionada. Falla si algún worktree
    /// la tiene en uso.
    ///
    /// Atención: los commits que solo estén en esa rama dejan de ser alcanzables; el
    /// llamador debe usarlo solo con ramas que creó él mismo.
    pub fn eliminar_rama(&self, rama: &str) -> Result<(), GitError> {
        validar_rama(rama)?;
        git(&self.raiz, &args!["branch", "-D", "--", rama])?;
        Ok(())
    }

    /// Indica si git ignora `ruta` (relativa a la raíz del repo) según `.gitignore`,
    /// `info/exclude` y `core.excludesFile`. Un archivo versionado nunca cuenta como
    /// ignorado. `check-ignore` compara la ruta tal cual, sin expandir comodines; se
    /// rechazan las rutas con `:` para que git no lea un prefijo mágico (`:(...)`).
    pub fn esta_ignorada(&self, ruta: &Path) -> Result<bool, GitError> {
        let relativa_simple = ruta
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        let con_dos_puntos = ruta.to_string_lossy().contains(':');
        if ruta.as_os_str().is_empty() || !relativa_simple || con_dos_puntos {
            return Err(GitError::ArgumentoInvalido(format!(
                "la ruta {} debe ser relativa a la raíz, sin `.`, `..` ni `:`",
                ruta.display()
            )));
        }
        match git(&self.raiz, &args!["check-ignore", "-q", "--", ruta]) {
            Ok(_) => Ok(true),
            // `check-ignore` termina con 1 cuando la ruta no está ignorada.
            Err(GitError::Comando {
                codigo: Some(1), ..
            }) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// Parsea `worktree list --porcelain -z`: campos terminados en NUL, registros separados
/// por un campo vacío.
fn parsear_porcelain(texto: &[u8]) -> Result<Vec<Worktree>, GitError> {
    let mut lista = Vec::new();
    let mut actual: Option<Worktree> = None;
    for campo in texto.split(|b| *b == 0) {
        if let Some(r) = campo.strip_prefix(b"worktree ") {
            lista.extend(actual.take());
            actual = Some(Worktree {
                ruta: bytes_a_ruta(r)?,
                head: None,
                rama: None,
            });
        } else if let Some(w) = actual.as_mut() {
            let campo = String::from_utf8_lossy(campo);
            if let Some(h) = campo.strip_prefix("HEAD ") {
                w.head = Some(h.to_string());
            } else if let Some(b) = campo.strip_prefix("branch ") {
                w.rama = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        }
    }
    lista.extend(actual);
    Ok(lista)
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn quitar_fin_de_linea_solo_quita_el_terminador() {
        assert_eq!(quitar_fin_de_linea(b"a\n"), b"a");
        assert_eq!(quitar_fin_de_linea(b"a\r\n"), b"a");
        assert_eq!(quitar_fin_de_linea(b"a \n"), b"a ");
        assert_eq!(quitar_fin_de_linea(b"a"), b"a");
    }

    #[test]
    fn porcelain_nul_conserva_saltos_y_espacios_en_rutas() {
        let t = "worktree /a/con\nsalto \0HEAD abc\0branch refs/heads/main\0\0worktree /b\0HEAD def\0detached\0\0";
        let l = parsear_porcelain(t.as_bytes()).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].ruta, PathBuf::from("/a/con\nsalto "));
        assert_eq!(l[0].rama.as_deref(), Some("main"));
        assert_eq!(l[1].head.as_deref(), Some("def"));
        assert_eq!(l[1].rama, None);
    }

    #[cfg(unix)]
    #[test]
    fn porcelain_conserva_bytes_no_utf8_en_rutas() {
        use std::os::unix::ffi::OsStrExt;
        let l = parsear_porcelain(b"worktree /a/\xff\xfe\0HEAD abc\0\0").unwrap();
        assert_eq!(l[0].ruta.as_os_str().as_bytes(), b"/a/\xff\xfe");
    }

    #[cfg(not(unix))]
    #[test]
    fn porcelain_rechaza_rutas_no_utf8() {
        assert!(parsear_porcelain(b"worktree /a/\xff\0HEAD abc\0\0").is_err());
    }
}

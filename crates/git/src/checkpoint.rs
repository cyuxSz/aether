use std::path::{Component, Path};

use crate::comando::{IndiceTemporal, args, git, git_con_indice};
use crate::error::GitError;
use crate::validar::validar_hilo;
use crate::worktree::Repo;

const PREFIJO: &str = "refs/aether/checkpoints";

/// Instantánea del árbol de trabajo guardada en una ref oculta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub hilo: String,
    pub numero: u32,
    pub referencia: String,
    pub commit: String,
}

impl Repo {
    /// Guarda el árbol de trabajo (con no rastreados, sin ignorados) en
    /// `refs/aether/checkpoints/<hilo>/<n>` sin tocar HEAD, ramas ni el índice del usuario.
    pub fn guardar_checkpoint(&self, hilo: &str) -> Result<Checkpoint, GitError> {
        validar_hilo(hilo)?;
        let numero = self
            .listar_checkpoints(hilo)?
            .last()
            .map_or(1, |c| c.numero + 1);
        let referencia = format!("{PREFIJO}/{hilo}/{numero}");
        let indice = IndiceTemporal::nuevo()?;
        let i = indice.ruta();
        git_con_indice(&self.raiz, i, &args!["read-tree", "HEAD"])?;
        git_con_indice(&self.raiz, i, &args!["add", "-A"])?;
        let arbol = git_con_indice(&self.raiz, i, &args!["write-tree"])?;
        let commit = git(
            &self.raiz,
            &args![
                "commit-tree",
                "--no-gpg-sign",
                "-p",
                "HEAD",
                "-m",
                format!("checkpoint aether {hilo} {numero}"),
                arbol.trim()
            ],
        )?
        .trim()
        .to_string();
        git(&self.raiz, &args!["update-ref", &referencia, &commit])?;
        Ok(Checkpoint {
            hilo: hilo.to_string(),
            numero,
            referencia,
            commit,
        })
    }

    /// Checkpoints del hilo en orden numérico.
    pub fn listar_checkpoints(&self, hilo: &str) -> Result<Vec<Checkpoint>, GitError> {
        validar_hilo(hilo)?;
        let prefijo = format!("{PREFIJO}/{hilo}/");
        let salida = git(
            &self.raiz,
            &args![
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                &prefijo
            ],
        )?;
        let mut lista = Vec::new();
        for linea in salida.lines() {
            let (nombre, commit) = linea
                .split_once(' ')
                .ok_or_else(|| GitError::Salida(linea.to_string()))?;
            if let Some(n) = nombre
                .strip_prefix(&prefijo)
                .and_then(|n| n.parse::<u32>().ok())
            {
                lista.push(Checkpoint {
                    hilo: hilo.to_string(),
                    numero: n,
                    referencia: nombre.to_string(),
                    commit: commit.to_string(),
                });
            }
        }
        lista.sort_by_key(|c| c.numero);
        Ok(lista)
    }

    /// Deja el árbol de trabajo igual a la instantánea: restaura archivos, borra los no
    /// ignorados que no estaban. No toca HEAD, ramas ni el índice del usuario.
    pub fn restaurar_checkpoint(&self, cp: &Checkpoint) -> Result<(), GitError> {
        if cp.commit.is_empty() || !cp.commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(GitError::ArgumentoInvalido(format!(
                "commit de checkpoint {:?} no válido",
                cp.commit
            )));
        }
        let indice = IndiceTemporal::nuevo()?;
        let i = indice.ruta();
        git_con_indice(&self.raiz, i, &args!["read-tree", &cp.commit])?;
        // Con el índice de la instantánea, "otros" = archivos no ignorados que sobran.
        let sobran = git_con_indice(
            &self.raiz,
            i,
            &args!["ls-files", "-z", "--others", "--exclude-standard"],
        )?;
        for rel in sobran.split('\0').filter(|s| !s.is_empty()) {
            self.borrar_relativo(Path::new(rel))?;
        }
        git_con_indice(&self.raiz, i, &args!["checkout-index", "-a", "-f"])?;
        Ok(())
    }

    fn borrar_relativo(&self, rel: &Path) -> Result<(), GitError> {
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(GitError::Salida(format!("ruta sospechosa: {rel:?}")));
        }
        match std::fs::remove_file(self.raiz.join(rel)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        // Quita directorios que quedaron vacíos (remove_dir falla si no lo están).
        let mut padre = rel.parent();
        while let Some(p) = padre.filter(|p| !p.as_os_str().is_empty()) {
            if std::fs::remove_dir(self.raiz.join(p)).is_err() {
                break;
            }
            padre = p.parent();
        }
        Ok(())
    }
}

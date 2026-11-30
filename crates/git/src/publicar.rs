use crate::comando::{args, ejecutar, git};
use crate::error::GitError;
use crate::validar::validar_rama;
use crate::worktree::Repo;

/// Datos de `gh pr create`.
#[derive(Debug, Clone)]
pub struct OpcionesPr {
    pub titulo: String,
    pub cuerpo: String,
    pub base: String,
    pub rama: String,
    pub borrador: bool,
}

/// Argumentos exactos de `gh pr create`; los valores van en forma `--opcion=valor`.
pub fn argumentos_pr(op: &OpcionesPr) -> Result<Vec<String>, GitError> {
    if op.titulo.trim().is_empty() {
        return Err(GitError::ArgumentoInvalido("título vacío".into()));
    }
    validar_rama(&op.base)?;
    validar_rama(&op.rama)?;
    let mut a = vec![
        "pr".to_string(),
        "create".to_string(),
        format!("--title={}", op.titulo),
        format!("--body={}", op.cuerpo),
        format!("--base={}", op.base),
        format!("--head={}", op.rama),
    ];
    if op.borrador {
        a.push("--draft".into());
    }
    Ok(a)
}

impl Repo {
    /// `add -A` + `commit`; devuelve el sha del nuevo commit.
    pub fn commit_todo(&self, mensaje: &str) -> Result<String, GitError> {
        if mensaje.trim().is_empty() {
            return Err(GitError::ArgumentoInvalido("mensaje vacío".into()));
        }
        git(&self.raiz, &args!["add", "-A"])?;
        git(&self.raiz, &args!["commit", format!("--message={mensaje}")])?;
        Ok(git(&self.raiz, &args!["rev-parse", "HEAD"])?
            .trim()
            .to_string())
    }

    pub fn push(&self, remoto: &str, rama: &str) -> Result<(), GitError> {
        validar_rama(remoto)?;
        if remoto.contains('/') {
            return Err(GitError::ArgumentoInvalido(format!(
                "remoto {remoto:?} no puede contener '/'"
            )));
        }
        validar_rama(rama)?;
        git(
            &self.raiz,
            &args!["push", "--set-upstream", "--", remoto, rama],
        )?;
        Ok(())
    }

    /// Ejecuta `gh pr create`; devuelve su stdout (la URL).
    pub fn crear_pr(&self, op: &OpcionesPr) -> Result<String, GitError> {
        let a: Vec<_> = argumentos_pr(op)?
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect();
        Ok(ejecutar("gh", &self.raiz, &a, None)?.trim().to_string())
    }
}

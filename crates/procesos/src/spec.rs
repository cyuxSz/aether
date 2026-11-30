//! Descripción de un proceso a lanzar.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;

pub const CAPACIDAD_STDERR_DEFECTO: usize = 64 * 1024;

enum CambioEnv {
    Poner(OsString, OsString),
    Quitar(OsString),
}

/// Programa, argumentos, directorio y entorno de un proceso.
pub struct Spec {
    programa: OsString,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    limpiar: bool,
    cambios: Vec<CambioEnv>,
    pub(crate) plazo_amable: Duration,
    pub(crate) capacidad_stderr: usize,
}

impl Spec {
    pub fn new(programa: impl AsRef<OsStr>) -> Self {
        Self {
            programa: programa.as_ref().to_owned(),
            args: Vec::new(),
            cwd: None,
            limpiar: false,
            cambios: Vec::new(),
            plazo_amable: Duration::from_secs(5),
            capacidad_stderr: CAPACIDAD_STDERR_DEFECTO,
        }
    }

    pub fn arg(mut self, a: impl AsRef<OsStr>) -> Self {
        self.args.push(a.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(mut self, a: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(a.into_iter().map(|x| x.as_ref().to_owned()));
        self
    }

    pub fn cwd(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_owned());
        self
    }

    pub fn env(mut self, k: impl AsRef<OsStr>, v: impl AsRef<OsStr>) -> Self {
        self.cambios.push(CambioEnv::Poner(
            k.as_ref().to_owned(),
            v.as_ref().to_owned(),
        ));
        self
    }

    pub fn quitar_env(mut self, k: impl AsRef<OsStr>) -> Self {
        self.cambios.push(CambioEnv::Quitar(k.as_ref().to_owned()));
        self
    }

    /// Descarta el entorno heredado; se aplica antes de `env`/`quitar_env`.
    pub fn limpiar_env(mut self) -> Self {
        self.limpiar = true;
        self
    }

    pub fn plazo_amable(mut self, d: Duration) -> Self {
        self.plazo_amable = d;
        self
    }

    pub fn capacidad_stderr(mut self, bytes: usize) -> Self {
        self.capacidad_stderr = bytes;
        self
    }

    pub(crate) fn comando(&self) -> Command {
        let mut c = Command::new(&self.programa);
        c.args(&self.args);
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        if self.limpiar {
            c.env_clear();
        }
        for cambio in &self.cambios {
            match cambio {
                CambioEnv::Poner(k, v) => c.env(k, v),
                CambioEnv::Quitar(k) => c.env_remove(k),
            };
        }
        c
    }
}

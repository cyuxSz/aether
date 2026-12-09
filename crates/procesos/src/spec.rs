//! Descripción de un proceso a lanzar.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;

pub const CAPACIDAD_STDERR_DEFECTO: usize = 64 * 1024;

/// Tope por defecto, en bytes, de una línea de stdout (16 MiB).
pub const MAX_BYTES_LINEA_DEFECTO: usize = 16 * 1024 * 1024;

/// Líneas de stdout encoladas por defecto antes de aplicar contrapresión.
pub const CAPACIDAD_LINEAS_DEFECTO: usize = 1024;

/// Bytes de stdout que pueden esperar sin consumir por defecto (64 MiB).
pub const MAX_BYTES_EN_VUELO_DEFECTO: usize = 64 * 1024 * 1024;

/// Variables del host que sí llegan al hijo por defecto (lista blanca).
#[cfg(windows)]
const ENTORNO_BASE: &[&str] = &[
    "PATH",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "USERNAME",
    "COMPUTERNAME",
];

#[cfg(not(windows))]
const ENTORNO_BASE: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TERM", "TMPDIR",
];

/// `CREATE_NO_WINDOW`: el hijo de consola no abre ventana propia cuando el
/// host es una app sin consola (subsistema GUI).
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Flags de creación que se aplican a todo proceso lanzado en Windows.
#[cfg(windows)]
pub(crate) fn flags_creacion() -> u32 {
    CREATE_NO_WINDOW
}

fn en_lista_blanca(k: &OsStr) -> bool {
    if ENTORNO_BASE.iter().any(|b| igual(OsStr::new(b), k)) {
        return true;
    }
    cfg!(not(windows)) && k.to_string_lossy().starts_with("XDG_")
}

/// Nombres de variable iguales (sin distinguir mayúsculas en Windows).
fn igual(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModoEnv {
    /// Solo la lista blanca del host (por defecto).
    Lista,
    /// Todo el entorno del host (opt-in explícito).
    Completo,
    /// Nada del host.
    Vacio,
}

enum CambioEnv {
    Poner(OsString, OsString),
    Quitar(OsString),
}

/// Programa, argumentos, directorio y entorno de un proceso.
pub struct Spec {
    programa: OsString,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    modo: ModoEnv,
    cambios: Vec<CambioEnv>,
    pub(crate) plazo_amable: Duration,
    pub(crate) capacidad_stderr: usize,
    pub(crate) max_bytes_linea: usize,
    pub(crate) capacidad_lineas: usize,
    pub(crate) max_bytes_en_vuelo: usize,
}

impl Spec {
    pub fn new(programa: impl AsRef<OsStr>) -> Self {
        Self {
            programa: programa.as_ref().to_owned(),
            args: Vec::new(),
            cwd: None,
            modo: ModoEnv::Lista,
            cambios: Vec::new(),
            plazo_amable: Duration::from_secs(5),
            capacidad_stderr: CAPACIDAD_STDERR_DEFECTO,
            max_bytes_linea: MAX_BYTES_LINEA_DEFECTO,
            capacidad_lineas: CAPACIDAD_LINEAS_DEFECTO,
            max_bytes_en_vuelo: MAX_BYTES_EN_VUELO_DEFECTO,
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

    /// Descarta todo el entorno del host; `env`/`quitar_env` se aplican encima.
    pub fn limpiar_env(mut self) -> Self {
        self.modo = ModoEnv::Vacio;
        self
    }

    /// Opt-in explícito: el hijo hereda TODO el entorno del host (puede
    /// incluir secretos). Por defecto solo recibe una lista blanca mínima.
    pub fn heredar_entorno_completo(mut self) -> Self {
        self.modo = ModoEnv::Completo;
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

    /// Tope de bytes por línea de stdout. Una línea más larga se descarta sin
    /// acumularla y se reporta como `Linea::Truncada`.
    pub fn max_bytes_linea(mut self, bytes: usize) -> Self {
        self.max_bytes_linea = bytes;
        self
    }

    /// Líneas de stdout que pueden esperar sin consumir (por defecto 1024).
    /// Al llenarse, el lector deja de leer y el hijo se bloquea al escribir.
    /// Debe ser mayor que 0; `lanzar` rechaza 0 con `InvalidInput`.
    pub fn capacidad_lineas(mut self, lineas: usize) -> Self {
        self.capacidad_lineas = lineas;
        self
    }

    /// Bytes de stdout que pueden esperar sin consumir (por defecto 64 MiB),
    /// además del tope por número de líneas. Al agotarse, el lector deja de
    /// leer y el hijo se bloquea al escribir. Se contabiliza en bloques de
    /// 1 KiB; una línea mayor que el presupuesto pasa sola cuando no hay
    /// otra en espera. Debe ser mayor que 0; `lanzar` rechaza 0 con
    /// `InvalidInput`.
    pub fn max_bytes_en_vuelo(mut self, bytes: usize) -> Self {
        self.max_bytes_en_vuelo = bytes;
        self
    }

    /// Entorno que recibirá el hijo: base según el modo + cambios en orden.
    pub(crate) fn entorno_efectivo(&self) -> Vec<(OsString, OsString)> {
        let mut env: Vec<(OsString, OsString)> = match self.modo {
            ModoEnv::Vacio => Vec::new(),
            ModoEnv::Completo => std::env::vars_os().collect(),
            ModoEnv::Lista => std::env::vars_os()
                .filter(|(k, _)| en_lista_blanca(k))
                .collect(),
        };
        for cambio in &self.cambios {
            match cambio {
                CambioEnv::Poner(k, v) => {
                    env.retain(|(c, _)| !igual(c, k));
                    env.push((k.clone(), v.clone()));
                }
                CambioEnv::Quitar(k) => env.retain(|(c, _)| !igual(c, k)),
            }
        }
        env
    }

    /// Resuelve el programa a una ruta absoluta sin mirar nunca el cwd.
    ///
    /// - Sin separador: se busca solo en las entradas absolutas del PATH del
    ///   entorno que recibirá el hijo (con PATHEXT en Windows).
    /// - Con separador: debe ser absoluta; las relativas se rechazan porque
    ///   dependerían del cwd (ambiguo y explotable).
    pub(crate) fn resolver_programa(&self, env: &[(OsString, OsString)]) -> io::Result<PathBuf> {
        let prog = Path::new(&self.programa);
        let con_separador =
            self.programa.to_string_lossy().contains(['/', '\\']) || prog.components().count() > 1;
        if con_separador || prog.is_absolute() {
            if prog.is_absolute() {
                return Ok(prog.to_owned());
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "ruta de programa relativa no permitida (use una absoluta): {}",
                    prog.display()
                ),
            ));
        }
        let buscar = |nombre: &str| env.iter().find(|(k, _)| igual(k, OsStr::new(nombre)));
        let path = buscar("PATH").map(|(_, v)| v.clone()).unwrap_or_default();
        let exts: Vec<String> = if cfg!(windows) {
            let pe = buscar("PATHEXT")
                .map(|(_, v)| v.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string());
            pe.split(';')
                .filter(|e| !e.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        for dir in std::env::split_paths(&path) {
            if !dir.is_absolute() {
                continue; // "", "." u otras entradas relativas dependen del cwd
            }
            let base = dir.join(&self.programa);
            let mut candidatos = Vec::new();
            if cfg!(not(windows)) || base.extension().is_some() {
                candidatos.push(base.clone());
            }
            for e in &exts {
                let mut c = base.clone().into_os_string();
                c.push(e);
                candidatos.push(PathBuf::from(c));
            }
            if let Some(c) = candidatos.into_iter().find(|c| es_ejecutable(c)) {
                return Ok(c);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "programa no encontrado en PATH: {}",
                self.programa.to_string_lossy()
            ),
        ))
    }

    pub(crate) fn comando(&self) -> io::Result<Command> {
        let env = self.entorno_efectivo();
        let ruta = self.resolver_programa(&env)?;
        let mut c = Command::new(ruta);
        c.args(&self.args);
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        c.env_clear();
        c.envs(env);
        #[cfg(windows)]
        c.creation_flags(flags_creacion());
        Ok(c)
    }
}

#[cfg(unix)]
fn es_ejecutable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn es_ejecutable(p: &Path) -> bool {
    extension_lanzable_en_windows(p) && std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// Extensiones que `Command::spawn` puede lanzar directamente en Windows:
/// `.exe` y `.com` como procesos, `.cmd` y `.bat` vía `cmd.exe`. Otras (p. ej.
/// `.js`, `.vbs`, `.ps1`) aparecen en `PATHEXT` pero `spawn` no las ejecuta.
#[cfg_attr(unix, allow(dead_code))]
fn extension_lanzable_en_windows(p: &Path) -> bool {
    p.extension().is_some_and(|e| {
        ["exe", "com", "cmd", "bat"]
            .iter()
            .any(|ok| e.eq_ignore_ascii_case(ok))
    })
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn lista_blanca_por_defecto_y_opt_in() {
        // CARGO_MANIFEST_DIR lo pone cargo en el entorno del host al correr
        // tests; no está en la lista blanca (fijar variables exige `unsafe`).
        const VAR: &str = "CARGO_MANIFEST_DIR";
        assert!(std::env::var_os(VAR).is_some(), "el host debe tenerla");
        let tiene =
            |env: &[(OsString, OsString)]| env.iter().any(|(k, _)| igual(k, OsStr::new(VAR)));
        assert!(!tiene(&Spec::new("x").entorno_efectivo()));
        assert!(tiene(
            &Spec::new("x").heredar_entorno_completo().entorno_efectivo()
        ));
        let e = Spec::new("x")
            .env("AETHER_X", "1")
            .quitar_env("PATH")
            .entorno_efectivo();
        assert!(e.iter().any(|(k, v)| k == "AETHER_X" && v == "1"));
        assert!(!e.iter().any(|(k, _)| igual(k, OsStr::new("PATH"))));
    }

    #[test]
    fn extension_lanzable_acepta_solo_las_que_spawn_lanza() {
        for ok in [
            "a.exe",
            "a.EXE",
            "a.Cmd",
            "a.bat",
            "a.COM",
            "C:\\x\\tool.Exe",
        ] {
            assert!(extension_lanzable_en_windows(Path::new(ok)), "{ok}");
        }
        for mal in ["a.js", "a.JS", "a.vbs", "setup.ps1", "tool", "a.exe.js"] {
            assert!(!extension_lanzable_en_windows(Path::new(mal)), "{mal}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn procesos_se_crean_sin_ventana_de_consola() {
        assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
        assert_ne!(flags_creacion() & CREATE_NO_WINDOW, 0);
    }

    #[cfg(windows)]
    #[test]
    fn resolver_salta_extensiones_no_lanzables_en_path() {
        let base = std::env::temp_dir().join(format!("aether_spec_{}", std::process::id()));
        let d1 = base.join("uno");
        let d2 = base.join("dos");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::write(d1.join("tool.js"), b"x").unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), d2.join("tool.exe")).unwrap();
        let path = std::env::join_paths([&d1, &d2]).unwrap();
        let env = vec![
            (OsString::from("PATH"), path),
            (OsString::from("PATHEXT"), OsString::from(".JS;.VBS;.EXE")),
        ];
        let r = Spec::new("tool").resolver_programa(&env);
        let r2 = Spec::new("setup.ps1").resolver_programa(&env);
        let _ = std::fs::remove_dir_all(&base);
        assert!(
            r.unwrap()
                .to_string_lossy()
                .eq_ignore_ascii_case(&d2.join("tool.exe").to_string_lossy())
        );
        assert!(r2.is_err());
    }
}

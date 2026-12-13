use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use crate::comando::{IndiceTemporal, args, bytes_a_ruta, git, git_con_indice};
use crate::error::GitError;
use crate::validar::validar_hilo;
use crate::worktree::Repo;

const PREFIJO: &str = "refs/aether/checkpoints";
const MAX_REINTENTOS: u32 = 32;
/// Intentos por número ante contención del lock de la ref.
const INTENTOS_LOCK: u32 = 3;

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
    /// La ref se crea de forma atómica (solo si no existe); ante una carrera reintenta con n+1.
    pub fn guardar_checkpoint(&self, hilo: &str) -> Result<Checkpoint, GitError> {
        validar_hilo(hilo)?;
        let numero = self
            .listar_checkpoints(hilo)?
            .last()
            .map_or(1, |c| c.numero + 1);
        self.guardar_checkpoint_desde(hilo, numero)
    }

    /// Como `guardar_checkpoint` pero empezando a intentar en `inicial`.
    pub(crate) fn guardar_checkpoint_desde(
        &self,
        hilo: &str,
        inicial: u32,
    ) -> Result<Checkpoint, GitError> {
        let indice = IndiceTemporal::nuevo()?;
        let i = indice.ruta();
        // HEAD sin nacer (repo sin commits): índice vacío y commit sin padre.
        let con_head = match git(
            &self.raiz,
            &args!["rev-parse", "--verify", "--quiet", "HEAD"],
        ) {
            Ok(_) => true,
            // Código 1: HEAD no resuelve. Solo es "sin nacer" si apunta a una rama (ref simbólica).
            Err(GitError::Comando {
                codigo: Some(1), ..
            }) => {
                git(&self.raiz, &args!["symbolic-ref", "-q", "HEAD"])?;
                false
            }
            Err(e) => return Err(e),
        };
        if con_head {
            git_con_indice(&self.raiz, i, &args!["read-tree", "HEAD"])?;
        } else {
            git_con_indice(&self.raiz, i, &args!["read-tree", "--empty"])?;
        }
        git_con_indice(&self.raiz, i, &args!["add", "-A"])?;
        let arbol = git_con_indice(&self.raiz, i, &args!["write-tree"])?;
        for numero in inicial..inicial.saturating_add(MAX_REINTENTOS) {
            let referencia = format!("{PREFIJO}/{hilo}/{numero}");
            let mut a = Vec::from(args!["commit-tree", "--no-gpg-sign"]);
            if con_head {
                a.extend(args!["-p", "HEAD"]);
            }
            a.extend(args![
                "-m",
                format!("checkpoint aether {hilo} {numero}"),
                arbol.trim()
            ]);
            let commit = git(&self.raiz, &a)?.trim().to_string();
            for intento in 0..INTENTOS_LOCK {
                // old-value vacío: update-ref solo crea la ref si no existe.
                match git(&self.raiz, &args!["update-ref", &referencia, &commit, ""]) {
                    Ok(_) => {
                        return Ok(Checkpoint {
                            hilo: hilo.to_string(),
                            numero,
                            referencia,
                            commit,
                        });
                    }
                    Err(e) => {
                        let existe = git(
                            &self.raiz,
                            &args!["rev-parse", "--verify", "--quiet", &referencia],
                        )
                        .is_ok();
                        if existe {
                            break;
                        }
                        // Contención del lock de la ref: espera y reintenta; si persiste,
                        // pasa al número siguiente.
                        let bloqueada = matches!(
                            &e,
                            GitError::Comando { stderr, .. } if stderr.contains("cannot lock ref")
                        );
                        if !bloqueada {
                            return Err(e);
                        }
                        if intento + 1 < INTENTOS_LOCK {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                    }
                }
            }
        }
        Err(GitError::Salida(format!(
            "no se pudo crear el checkpoint de {hilo}: {MAX_REINTENTOS} números ocupados"
        )))
    }

    /// Borra la ref del checkpoint solo si sigue apuntando a su commit.
    pub fn eliminar_checkpoint(&self, cp: &Checkpoint) -> Result<(), GitError> {
        validar_hilo(&cp.hilo)?;
        if cp.referencia != format!("{PREFIJO}/{}/{}", cp.hilo, cp.numero) {
            return Err(GitError::ArgumentoInvalido(format!(
                "referencia de checkpoint {:?} no válida",
                cp.referencia
            )));
        }
        if cp.commit.is_empty() || !cp.commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(GitError::ArgumentoInvalido(format!(
                "commit de checkpoint {:?} no válido",
                cp.commit
            )));
        }
        git(
            &self.raiz,
            &args!["update-ref", "-d", &cp.referencia, &cp.commit],
        )?;
        Ok(())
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
    ///
    /// Atención: es destructivo. Borra los archivos no ignorados creados después de la
    /// instantánea y sobrescribe los modificados. Antes de tocar nada guarda un checkpoint
    /// de seguridad del estado actual (en el mismo hilo) y lo devuelve: restaurarlo deshace
    /// esta restauración. El llamador sigue obligado a obtener la confirmación del usuario y a
    /// garantizar que ningún agente escribe en el árbol mientras dura la restauración.
    ///
    /// Si una ruta de archivo de la instantánea es hoy un directorio con contenido que la
    /// restauración no borraría (ignorados, repos anidados), falla con `ArgumentoInvalido` sin
    /// haber borrado nada ni crear el checkpoint de seguridad. Si falla ya con el árbol en
    /// marcha, devuelve `RestauracionFallida` con la referencia del checkpoint de seguridad.
    pub fn restaurar_checkpoint(&self, cp: &Checkpoint) -> Result<Checkpoint, GitError> {
        validar_hilo(&cp.hilo)?;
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
        let sobran: Vec<&str> = sobran.split('\0').filter(|s| !s.is_empty()).collect();
        // Preflight: nada se borra si alguna entrada sobrante es un directorio (p. ej. un
        // repo anidado), que `borrar_relativo` no sabe quitar.
        for rel in &sobran {
            let ruta = Path::new(rel);
            if !ruta.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(GitError::Salida(format!("ruta sospechosa: {ruta:?}")));
            }
            if let Some(enlace) = self.ancestro_enlace(ruta) {
                return Err(GitError::ArgumentoInvalido(format!(
                    "no se puede restaurar: {enlace:?} (ancestro de {rel:?}) es un enlace y su destino podría perderse"
                )));
            }
            let es_dir = std::fs::symlink_metadata(self.raiz.join(ruta))
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if rel.ends_with('/') || es_dir {
                return Err(GitError::Salida(format!(
                    "no se puede restaurar: {rel:?} es un directorio no rastreado (repo anidado)"
                )));
            }
        }
        self.rechazar_colisiones(&indice, &sobran)?;
        // Ya se sabe que se restaura: guarda el estado actual antes de tocar nada.
        let seguridad = self.guardar_checkpoint(&cp.hilo)?;
        let aplicar = || -> Result<(), GitError> {
            for rel in &sobran {
                self.borrar_relativo(Path::new(rel))?;
            }
            git_con_indice(&self.raiz, i, &args!["checkout-index", "-a", "-f"])?;
            Ok(())
        };
        match aplicar() {
            Ok(()) => Ok(seguridad),
            Err(causa) => Err(GitError::RestauracionFallida {
                referencia: seguridad.referencia,
                causa: Box::new(causa),
            }),
        }
    }

    /// Falla si el checkout forzado destruiría datos ajenos a la restauración:
    /// - una ruta de la instantánea es hoy un directorio con algo que no está en `sobran`;
    /// - una ruta es hoy un enlace (simbólico, junction, reparse point) y la instantánea no
    ///   guarda un enlace simbólico ahí: el checkout podría vaciar el destino del enlace;
    /// - un ancestro de una ruta existe y no es un directorio real, y la restauración no lo
    ///   iba a borrar de todos modos (está en `sobran`).
    fn rechazar_colisiones(
        &self,
        indice: &IndiceTemporal,
        sobran: &[&str],
    ) -> Result<(), GitError> {
        let propios: HashSet<PathBuf> = sobran.iter().map(PathBuf::from).collect();
        let entradas = indice.git_bytes(&self.raiz, &args!["ls-files", "-z", "-s"])?;
        for entrada in entradas.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let Some(tab) = entrada.iter().position(|b| *b == b'\t') else {
                continue;
            };
            // Los submódulos (160000) son directorios legítimos.
            if entrada.starts_with(b"160000 ") {
                continue;
            }
            let es_symlink = entrada.starts_with(b"120000 ");
            let rel = bytes_a_ruta(&entrada[tab + 1..])?;
            // Ancestros: deben ser directorios reales o ir a ser borrados por la restauración.
            let mut acumulada = PathBuf::new();
            let padre = rel.parent().unwrap_or(Path::new(""));
            for comp in padre.components() {
                acumulada.push(comp);
                let Ok(m) = std::fs::symlink_metadata(self.raiz.join(&acumulada)) else {
                    break;
                };
                if m.is_dir() && !es_enlace(&m) {
                    continue;
                }
                if propios.contains(&acumulada) {
                    break;
                }
                return Err(GitError::ArgumentoInvalido(format!(
                    "no se puede restaurar: {acumulada:?} (ancestro de {rel:?}) existe y no es un directorio, y se perdería"
                )));
            }
            let Ok(m) = std::fs::symlink_metadata(self.raiz.join(&rel)) else {
                continue;
            };
            if es_enlace(&m) {
                if es_symlink && m.file_type().is_symlink() {
                    continue;
                }
                return Err(GitError::ArgumentoInvalido(format!(
                    "no se puede restaurar: {rel:?} es hoy un enlace y su destino podría perderse"
                )));
            }
            if m.is_dir()
                && let Some(ajeno) = self.contenido_ajeno(&rel, &propios)?
            {
                return Err(GitError::ArgumentoInvalido(format!(
                    "no se puede restaurar: {rel:?} es hoy un directorio y {ajeno:?} se perdería"
                )));
            }
        }
        Ok(())
    }

    /// Primer elemento no directorio bajo `dir` (relativo a la raíz) que no está en `propios`.
    fn contenido_ajeno(
        &self,
        dir: &Path,
        propios: &HashSet<PathBuf>,
    ) -> Result<Option<PathBuf>, GitError> {
        for e in std::fs::read_dir(self.raiz.join(dir))? {
            let e = e?;
            let rel = dir.join(e.file_name());
            if e.file_type()?.is_dir() {
                if let Some(a) = self.contenido_ajeno(&rel, propios)? {
                    return Ok(Some(a));
                }
            } else if !propios.contains(&rel) {
                return Ok(Some(rel));
            }
        }
        Ok(None)
    }

    /// Primer ancestro de `rel` (relativo a la raíz) que es un enlace, si lo hay.
    fn ancestro_enlace(&self, rel: &Path) -> Option<PathBuf> {
        let mut acumulada = PathBuf::new();
        for comp in rel.parent().unwrap_or(Path::new("")).components() {
            acumulada.push(comp);
            match std::fs::symlink_metadata(self.raiz.join(&acumulada)) {
                Ok(m) if es_enlace(&m) => return Some(acumulada),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        None
    }

    fn borrar_relativo(&self, rel: &Path) -> Result<(), GitError> {
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(GitError::Salida(format!("ruta sospechosa: {rel:?}")));
        }
        if let Some(enlace) = self.ancestro_enlace(rel) {
            return Err(GitError::ArgumentoInvalido(format!(
                "no se borra {rel:?}: {enlace:?} es un enlace"
            )));
        }
        // Defensa adicional: el padre real debe quedar bajo la raíz real.
        if let Some(padre) = rel.parent().filter(|p| !p.as_os_str().is_empty())
            && let Ok(padre_real) = self.raiz.join(padre).canonicalize()
        {
            let raiz_real = self.raiz.canonicalize()?;
            if !padre_real.starts_with(&raiz_real) {
                return Err(GitError::ArgumentoInvalido(format!(
                    "no se borra {rel:?}: queda fuera de la raíz"
                )));
            }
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

/// Enlace simbólico, junction o cualquier reparse point.
fn es_enlace(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink() || es_reparse_point(m)
}

#[cfg(windows)]
fn es_reparse_point(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    m.file_attributes() & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn es_reparse_point(_m: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use std::process::Command;

    fn g(dir: &Path, a: &[&str]) {
        let o = Command::new("git")
            .args(a)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{a:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    fn repo() -> (tempfile::TempDir, Repo) {
        let tmp = tempfile::TempDir::new().unwrap();
        let r = tmp.path().join("r");
        std::fs::create_dir(&r).unwrap();
        g(&r, &["init", "-q"]);
        for (k, v) in [
            ("user.name", "P"),
            ("user.email", "p@e.com"),
            ("commit.gpgsign", "false"),
        ] {
            g(&r, &["config", k, v]);
        }
        std::fs::write(r.join("a"), "1").unwrap();
        g(&r, &["add", "-A"]);
        g(&r, &["commit", "-q", "-m", "i"]);
        let repo = Repo::abrir(&r).unwrap();
        (tmp, repo)
    }

    #[test]
    fn rev_parse_que_falla_distinto_de_head_sin_nacer_propaga_el_error() {
        let (t, repo) = repo();
        let git_dir = repo.raiz().join(".git");
        // HEAD ilegible: rev-parse falla con un código distinto de 1.
        std::fs::write(git_dir.join("HEAD"), "basura\n").unwrap();
        afirmar_error_de_rev_parse(repo.guardar_checkpoint_desde("h", 1));
        assert!(!git_dir.join("refs/aether").exists());
        // Directorio que no es repo: también error de rev-parse, sin checkpoint.
        let fuera = Repo {
            raiz: t.path().to_path_buf(),
        };
        afirmar_error_de_rev_parse(fuera.guardar_checkpoint_desde("h", 1));
    }

    /// El error debe venir de `rev-parse` (no de un paso posterior) y no ser el
    /// código 1, el único que se trata como HEAD sin nacer.
    fn afirmar_error_de_rev_parse<T: std::fmt::Debug>(r: Result<T, GitError>) {
        match r {
            Err(GitError::Comando {
                comando, codigo, ..
            }) => {
                assert!(comando.contains("rev-parse"), "comando: {comando}");
                assert_ne!(codigo, Some(1));
            }
            otro => panic!("se esperaba un error de rev-parse: {otro:?}"),
        }
    }

    #[test]
    fn carrera_no_pierde_instantaneas() {
        let (_t, repo) = repo();
        let c1 = repo.guardar_checkpoint("h").unwrap();
        // Escritores que calcularon un número ya ocupado: ninguno pisa a otro.
        let a = repo.guardar_checkpoint_desde("h", 2).unwrap();
        let b = repo.guardar_checkpoint_desde("h", 2).unwrap();
        let c = repo.guardar_checkpoint_desde("h", 1).unwrap();
        assert_eq!((c1.numero, a.numero, b.numero, c.numero), (1, 2, 3, 4));
        let lista = repo.listar_checkpoints("h").unwrap();
        assert_eq!(lista.len(), 4);
        assert_eq!(lista[0].commit, c1.commit);
        assert_eq!(lista[1].commit, a.commit);
        assert_eq!(lista[2].commit, b.commit);
    }

    #[test]
    fn agotar_reintentos_da_error_claro() {
        let (_t, repo) = repo();
        let c1 = repo.guardar_checkpoint("h").unwrap();
        for n in 2..1 + MAX_REINTENTOS {
            g(
                &repo.raiz,
                &["update-ref", &format!("{PREFIJO}/h/{n}"), &c1.commit],
            );
        }
        // 1..=MAX_REINTENTOS ocupados.
        let e = repo.guardar_checkpoint_desde("h", 1).unwrap_err();
        assert!(matches!(e, GitError::Salida(_)), "{e:?}");
    }

    #[test]
    fn contencion_de_lock_pasa_al_siguiente_numero() {
        let (_t, repo) = repo();
        let dir = repo.raiz.join(".git/refs/aether/checkpoints/h");
        std::fs::create_dir_all(&dir).unwrap();
        // Lock ajeno sobre el número 1: la ref no existe, pero no se puede crear.
        std::fs::write(dir.join("1.lock"), "").unwrap();
        let cp = repo.guardar_checkpoint_desde("h", 1).unwrap();
        assert_eq!(cp.numero, 2);
    }

    #[test]
    fn checkpoint_con_head_sin_nacer_no_tiene_padre() {
        let tmp = tempfile::TempDir::new().unwrap();
        let r = tmp.path().join("r");
        std::fs::create_dir(&r).unwrap();
        g(&r, &["init", "-q"]);
        g(&r, &["config", "user.name", "P"]);
        g(&r, &["config", "user.email", "p@e.com"]);
        std::fs::write(r.join("a"), "1").unwrap();
        let repo = Repo::abrir(&r).unwrap();
        let cp = repo.guardar_checkpoint("h").unwrap();
        let o = Command::new("git")
            .args(["rev-list", "--parents", "-n", "1", &cp.commit])
            .current_dir(&r)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), cp.commit);
        let o = Command::new("git")
            .args(["ls-tree", "--name-only", &cp.commit])
            .current_dir(&r)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "a");
    }

    fn instantanea_con_d_f() -> (tempfile::TempDir, Repo, Checkpoint) {
        let (t, repo) = repo();
        std::fs::create_dir(repo.raiz.join("d")).unwrap();
        std::fs::write(repo.raiz.join("d/f"), "x").unwrap();
        let cp = repo.guardar_checkpoint("h").unwrap();
        std::fs::remove_dir_all(repo.raiz.join("d")).unwrap();
        (t, repo, cp)
    }

    /// mklink no acepta el prefijo de rutas extendidas ni barras normales.
    #[cfg(windows)]
    fn sin_prefijo(p: &Path) -> PathBuf {
        let s = p.to_string_lossy();
        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).replace('/', r"\"))
    }

    #[cfg(windows)]
    #[test]
    fn junction_en_destino_se_rechaza_sin_tocar_su_contenido() {
        let (t, repo, cp) = instantanea_con_d_f();
        let fuera = t.path().join("fuera");
        std::fs::create_dir(&fuera).unwrap();
        std::fs::write(fuera.join("valioso"), "v").unwrap();
        let salida = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(sin_prefijo(&repo.raiz.join("d")))
            .arg(sin_prefijo(&fuera))
            .output();
        let ok = matches!(&salida, Ok(o) if o.status.success());
        assert!(ok, "mklink /J falló: {salida:?}");
        let e = repo.restaurar_checkpoint(&cp).unwrap_err();
        assert!(matches!(e, GitError::ArgumentoInvalido(_)), "{e:?}");
        assert_eq!(std::fs::read_to_string(fuera.join("valioso")).unwrap(), "v");
        assert!(std::fs::symlink_metadata(repo.raiz.join("d")).is_ok());
    }

    #[cfg(windows)]
    fn crear_junction(enlace: &Path, destino: &Path) {
        let salida = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(sin_prefijo(enlace))
            .arg(sin_prefijo(destino))
            .output();
        assert!(
            matches!(&salida, Ok(o) if o.status.success()),
            "mklink /J falló: {salida:?}"
        );
    }

    #[cfg(windows)]
    fn crear_enlace_dir(enlace: &Path, destino: &Path) {
        crear_junction(enlace, destino);
    }

    #[cfg(unix)]
    fn crear_enlace_dir(enlace: &Path, destino: &Path) {
        std::os::unix::fs::symlink(destino, enlace).unwrap();
    }

    /// Enlace no rastreado creado después de la instantánea: nunca se borra su destino.
    #[test]
    fn enlace_no_rastreado_posterior_no_borra_fuera_de_la_raiz() {
        let (t, repo) = repo();
        let cp = repo.guardar_checkpoint("h").unwrap();
        let fuera = t.path().join("fuera");
        std::fs::create_dir(&fuera).unwrap();
        std::fs::write(fuera.join("x"), "v").unwrap();
        crear_enlace_dir(&repo.raiz.join("d"), &fuera);
        let r = repo.restaurar_checkpoint(&cp);
        assert!(
            matches!(r, Err(GitError::ArgumentoInvalido(_)) | Ok(_)),
            "{r:?}"
        );
        assert_eq!(std::fs::read_to_string(fuera.join("x")).unwrap(), "v");
    }

    #[cfg(unix)]
    #[test]
    fn entrada_de_instantanea_que_hoy_es_enlace_se_rechaza() {
        let (t, repo) = repo();
        std::fs::write(repo.raiz.join("d"), "f").unwrap();
        let cp = repo.guardar_checkpoint("h").unwrap();
        std::fs::remove_file(repo.raiz.join("d")).unwrap();
        let fuera = t.path().join("fuera");
        std::fs::create_dir(&fuera).unwrap();
        std::fs::write(fuera.join("valioso"), "v").unwrap();
        std::os::unix::fs::symlink(&fuera, repo.raiz.join("d")).unwrap();
        let e = repo.restaurar_checkpoint(&cp).unwrap_err();
        assert!(matches!(e, GitError::ArgumentoInvalido(_)), "{e:?}");
        assert_eq!(std::fs::read_to_string(fuera.join("valioso")).unwrap(), "v");
    }

    #[cfg(windows)]
    #[test]
    fn entrada_de_instantanea_que_hoy_es_junction_se_rechaza() {
        let (t, repo) = repo();
        std::fs::write(repo.raiz.join("d"), "f").unwrap();
        let cp = repo.guardar_checkpoint("h").unwrap();
        std::fs::remove_file(repo.raiz.join("d")).unwrap();
        let fuera = t.path().join("fuera");
        std::fs::create_dir(&fuera).unwrap();
        std::fs::write(fuera.join("valioso"), "v").unwrap();
        crear_junction(&repo.raiz.join("d"), &fuera);
        let e = repo.restaurar_checkpoint(&cp).unwrap_err();
        assert!(matches!(e, GitError::ArgumentoInvalido(_)), "{e:?}");
        assert_eq!(std::fs::read_to_string(fuera.join("valioso")).unwrap(), "v");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_a_directorio_en_destino_no_se_atraviesa() {
        let (t, repo, cp) = instantanea_con_d_f();
        let fuera = t.path().join("fuera");
        std::fs::create_dir(&fuera).unwrap();
        std::fs::write(fuera.join("valioso"), "v").unwrap();
        std::os::unix::fs::symlink(&fuera, repo.raiz.join("d")).unwrap();
        // Un symlink no rastreado es una entrada sobrante: se quita el enlace sin
        // tocar su destino y se restaura el directorio real.
        repo.restaurar_checkpoint(&cp).unwrap();
        let m = std::fs::symlink_metadata(repo.raiz.join("d")).unwrap();
        assert!(m.is_dir(), "d debe ser un directorio real");
        assert_eq!(std::fs::read_to_string(repo.raiz.join("d/f")).unwrap(), "x");
        assert!(!fuera.join("f").exists());
        assert_eq!(std::fs::read_to_string(fuera.join("valioso")).unwrap(), "v");
    }

    #[test]
    fn ancestro_ignorado_que_es_archivo_se_rechaza() {
        let (_t, repo, cp) = instantanea_con_d_f();
        std::fs::write(
            repo.raiz.join(".git/info/exclude"),
            "d
",
        )
        .unwrap();
        std::fs::write(repo.raiz.join("d"), "ignorado").unwrap();
        let e = repo.restaurar_checkpoint(&cp).unwrap_err();
        assert!(matches!(e, GitError::ArgumentoInvalido(_)), "{e:?}");
        assert_eq!(
            std::fs::read_to_string(repo.raiz.join("d")).unwrap(),
            "ignorado"
        );
    }

    #[test]
    fn ancestro_rastreado_e_ignorado_que_es_archivo_se_rechaza() {
        let (_t, repo, cp) = instantanea_con_d_f();
        std::fs::write(repo.raiz.join("d"), "rastreado").unwrap();
        g(&repo.raiz, &["add", "--", "d"]);
        std::fs::write(
            repo.raiz.join(".git/info/exclude"),
            "d
",
        )
        .unwrap();
        let e = repo.restaurar_checkpoint(&cp).unwrap_err();
        assert!(matches!(e, GitError::ArgumentoInvalido(_)), "{e:?}");
        assert_eq!(
            std::fs::read_to_string(repo.raiz.join("d")).unwrap(),
            "rastreado"
        );
    }

    #[test]
    fn ancestro_archivo_no_ignorado_se_restaura() {
        let (_t, repo, cp) = instantanea_con_d_f();
        std::fs::write(repo.raiz.join("d"), "nuevo").unwrap();
        repo.restaurar_checkpoint(&cp).unwrap();
        assert_eq!(std::fs::read_to_string(repo.raiz.join("d/f")).unwrap(), "x");
    }
}

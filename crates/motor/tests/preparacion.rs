//! Pruebas de la preparación del worktree de un hilo: archivos copiados desde el
//! checkout y comandos declarados en `.aether/setup.json`, ejecutados solo al crear
//! el worktree y solo si el proyecto es de confianza.
//!
//! Usa repos git temporales (CLI `git` del sistema, sin red), el binario auxiliar
//! `eco_prueba` de `aether-procesos` como comando de preparación y `claude_prueba`
//! de `aether-proveedores` como agente. El fixture del agente solo existe en el
//! worktree: si el agente arranca en otra carpeta, el turno falla.

use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use aether_core::almacen::Almacen;
use aether_core::dominio::{EstadoTurno, Instante};
use aether_core::ids::{HiloId, ProyectoId, TurnoId};
use aether_core::orquestador::Comando;
use aether_motor::preparacion::{
    ARCHIVO_PREPARACION, ConfigPreparacion, ErrorPreparacion, MAX_ARCHIVOS_COPIADOS,
    MAX_BYTES_ARCHIVO_PREPARACION, MAX_BYTES_SALIDA_PREPARACION, MAX_COMANDOS_PREPARACION,
    PLAZO_COMANDO_DEFECTO, PLAZO_COMANDO_MAXIMO,
};
use aether_motor::{ErrorMotor, EventoMotor, MotorHilo, OpcionesWorktree};
use aether_proveedores::agente::ConfigAgente;
use aether_proveedores::claude::ConfigClaude;
use serde_json::{Value, json};
use tempfile::TempDir;

// ---------- binarios auxiliares ----------

static COMPILAR_PROVEEDORES: Once = Once::new();
static COMPILAR_PROCESOS: Once = Once::new();

fn raiz_workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("raíz del workspace")
        .to_path_buf()
}

fn dir_perfil_target() -> PathBuf {
    let exe = std::env::current_exe().expect("ruta del binario de prueba");
    for ancestro in exe.ancestors() {
        if matches!(
            ancestro.file_name().and_then(|n| n.to_str()),
            Some("deps" | "build")
        ) && let Some(perfil) = ancestro.parent()
        {
            return perfil.to_path_buf();
        }
    }
    let perfil = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| raiz_workspace().join("target"))
        .join(perfil)
}

fn ruta_binario(nombre: &str, paquete: &str, una_vez: &Once) -> PathBuf {
    let ruta = dir_perfil_target().join(format!("{nombre}{}", std::env::consts::EXE_SUFFIX));
    if !ruta.is_file() {
        una_vez.call_once(|| {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
            let mut cmd = Command::new(cargo);
            cmd.current_dir(raiz_workspace())
                .args(["build", "-p", paquete, "--bin", nombre]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let estado = cmd.status().expect("compilar binario auxiliar");
            assert!(estado.success(), "falló la compilación de {nombre}");
        });
    }
    assert!(ruta.is_file(), "no se encontró {}", ruta.display());
    ruta
}

/// Ruta absoluta de `eco_prueba` como texto, para usarla en `argv[0]`.
fn eco() -> String {
    ruta_binario("eco_prueba", "aether-procesos", &COMPILAR_PROCESOS)
        .to_string_lossy()
        .into_owned()
}

fn fixture_simple() -> String {
    let ruta = raiz_workspace()
        .join("crates")
        .join("proveedores")
        .join("tests")
        .join("fixtures")
        .join("simple.ndjson");
    fs::read_to_string(ruta).expect("leer fixture simple")
}

/// Claude falso que reproduce `fixture.ndjson` relativo a su directorio de trabajo.
fn config_claude_relativa() -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: ruta_binario("claude_prueba", "aether-proveedores", &COMPILAR_PROVEEDORES)
            .into_os_string(),
        ..ConfigClaude::default()
    };
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        OsString::from("fixture.ndjson"),
    ));
    ConfigAgente::Claude(cfg)
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(60), f)
        .await
        .expect("tiempo agotado en prueba")
}

// ---------- git ----------

const VARIABLES_GIT: [&str; 12] = [
    "GIT_DIR",
    "GIT_CONFIG",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

fn git_salida(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("git");
    for v in VARIABLES_GIT {
        cmd.env_remove(v);
    }
    cmd.args(args)
        .current_dir(dir)
        .output()
        .expect("git en PATH")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let salida = git_salida(dir, args);
    assert!(
        salida.status.success(),
        "git {args:?} falló: {}",
        String::from_utf8_lossy(&salida.stderr)
    );
    String::from_utf8_lossy(&salida.stdout)
        .trim_end()
        .to_string()
}

/// Repo temporal en `proyecto/` con `a.txt`, `fixture.ndjson` y, si se da,
/// `.aether/setup.json` en el commit inicial. El fixture se borra del checkout.
fn repo_con_preparacion(preparacion: Option<&Value>) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().expect("directorio temporal");
    let raiz = tmp.path().join("proyecto");
    fs::create_dir(&raiz).expect("crear repo");
    git(&raiz, &["init", "-q", "--initial-branch=main"]);
    for (k, v) in [
        ("user.name", "Prueba"),
        ("user.email", ""),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(&raiz, &["config", k, v]);
    }
    fs::write(raiz.join("a.txt"), "uno").expect("escribir a.txt");
    fs::write(raiz.join("fixture.ndjson"), fixture_simple()).expect("escribir fixture");
    if let Some(p) = preparacion {
        escribir_preparacion(&raiz, p);
    }
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "inicial"]);
    fs::remove_file(raiz.join("fixture.ndjson")).expect("borrar fixture del checkout");
    (tmp, raiz)
}

fn escribir_preparacion(raiz: &Path, p: &Value) {
    let ruta = raiz.join(ARCHIVO_PREPARACION);
    fs::create_dir_all(ruta.parent().expect("carpeta del archivo")).expect("crear carpeta");
    fs::write(ruta, serde_json::to_string_pretty(p).expect("serializar")).expect("escribir");
}

/// Añade `rutas` a `.gitignore` y lo confirma, para que el worktree lo herede.
fn ignorar(repo: &Path, rutas: &[&str]) {
    let mut texto = rutas.join("\n");
    texto.push('\n');
    fs::write(repo.join(".gitignore"), texto).expect("escribir .gitignore");
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-q", "-m", "ignorar"]);
}

fn cantidad_worktrees(repo: &Path) -> usize {
    git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

/// Ruta canónica sin el prefijo `\\?\` que añade Windows.
fn canonica(p: &Path) -> PathBuf {
    let c = fs::canonicalize(p).expect("canonicalizar");
    let s = c.to_string_lossy().into_owned();
    match s.strip_prefix(r"\\?\") {
        Some(resto) => PathBuf::from(resto),
        None => c,
    }
}

fn misma_ruta(a: &Path, b: &Path) -> bool {
    let (a, b) = (canonica(a), canonica(b));
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

// ---------- almacén y motor ----------

fn almacen_con_proyecto(ruta: &Path) -> (Arc<Mutex<Almacen>>, ProyectoId) {
    let mut almacen = Almacen::en_memoria().expect("almacén en memoria");
    let proyecto = ProyectoId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: proyecto,
                nombre: "Proyecto".to_owned(),
                ruta: ruta.to_string_lossy().into_owned(),
            },
            Instante(1),
        )
        .expect("crear proyecto");
    (Arc::new(Mutex::new(almacen)), proyecto)
}

fn opciones(base: &Path, confianza: bool) -> OpcionesWorktree {
    OpcionesWorktree {
        directorio_base: base.to_path_buf(),
        proyecto_de_confianza: confianza,
    }
}

fn motor_nuevo(
    almacen: &Arc<Mutex<Almacen>>,
    proyecto: ProyectoId,
    base: &Path,
    confianza: bool,
) -> MotorHilo {
    MotorHilo::crear_con_worktree(
        Arc::clone(almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(),
        opciones(base, confianza),
    )
    .expect("crear motor con worktree")
}

fn contar_mensajes_y_turnos(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId) -> (usize, usize) {
    let guard = almacen.lock().expect("lock");
    (
        guard.mensajes_de_hilo(hilo).expect("mensajes").len(),
        guard.turnos_de_hilo(hilo).expect("turnos").len(),
    )
}

fn cantidad_checkpoints(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId) -> usize {
    almacen
        .lock()
        .expect("lock")
        .checkpoints_de_hilo(hilo)
        .expect("checkpoints")
        .len()
}

async fn completar_turno(motor: &mut MotorHilo, turno: TurnoId) -> EstadoTurno {
    while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
        if let EventoMotor::TurnoFinalizado {
            turno: t, estado, ..
        } = ev
        {
            assert_eq!(t, turno);
            return estado;
        }
    }
    panic!("la sesión terminó sin TurnoFinalizado");
}

async fn turno_completo(motor: &mut MotorHilo) -> TurnoId {
    let turno = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar mensaje");
    assert_eq!(
        completar_turno(motor, turno).await,
        EstadoTurno::Completado,
        "el agente no arrancó en el worktree"
    );
    turno
}

/// Preparación con un único comando que falla si llega a ejecutarse.
fn preparacion_que_falla() -> Value {
    json!({ "comandos": [ { "argv": [eco(), "salir", "7"] } ] })
}

fn error_de_preparacion(r: Result<TurnoId, ErrorMotor>) -> ErrorPreparacion {
    match r {
        Err(ErrorMotor::Preparacion(e)) => e,
        otro => panic!("se esperaba un error de preparación: {otro:?}"),
    }
}

// ---------- cuándo se ejecuta ----------

#[tokio::test]
async fn sin_confianza_no_se_copia_ni_se_ejecuta_nada() {
    let p = json!({
        "copiar": ["local.txt"],
        "comandos": [ { "argv": [eco(), "salir", "7"] } ]
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    fs::write(repo.join("local.txt"), "secreto local").expect("escribir local.txt");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, false);
    turno_completo(&mut motor).await;

    assert!(motor.preparacion().is_none());
    let wt = motor.worktree().expect("worktree").clone();
    assert!(!Path::new(&wt.ruta).join("local.txt").exists());
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn con_confianza_copia_y_ejecuta_en_el_worktree_antes_del_primer_checkpoint() {
    let p = json!({
        "copiar": ["local.txt", "config/dev.env"],
        "comandos": [
            { "argv": [eco(), "cwd"] },
            { "argv": [eco(), "salir", "0"], "plazo_segundos": 30 }
        ]
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    ignorar(&repo, &["local.txt", "config/dev.env"]);
    fs::write(repo.join("local.txt"), "valor local").expect("escribir local.txt");
    fs::create_dir_all(repo.join("config")).expect("crear config");
    fs::write(repo.join("config").join("dev.env"), "CLAVE=1").expect("escribir dev.env");
    let estado_antes = git(&repo, &["status", "--porcelain"]);
    let head_antes = git(&repo, &["rev-parse", "HEAD"]);
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    let hilo = motor.hilo_id();
    let turno = turno_completo(&mut motor).await;

    let wt = motor.worktree().expect("worktree").clone();
    let raiz_wt = PathBuf::from(&wt.ruta);
    assert_eq!(
        fs::read_to_string(raiz_wt.join("local.txt")).expect("local.txt copiado"),
        "valor local"
    );
    assert_eq!(
        fs::read_to_string(raiz_wt.join("config").join("dev.env")).expect("dev.env copiado"),
        "CLAVE=1"
    );

    let resultado = motor.preparacion().expect("resultado de la preparación");
    assert_eq!(resultado.copiados, vec!["local.txt", "config/dev.env"]);
    assert!(resultado.omitidos.is_empty());
    assert_eq!(resultado.comandos.len(), 2);
    assert!(resultado.comandos.iter().all(|c| c.codigo == Some(0)));
    assert_eq!(
        resultado.comandos[1].argv,
        vec![eco(), "salir".into(), "0".into()]
    );

    // El comando corrió en la raíz del worktree, nunca en el checkout.
    let linea: Value =
        serde_json::from_str(resultado.comandos[0].stdout.trim()).expect("salida JSON de cwd");
    let cwd = PathBuf::from(linea["cwd"].as_str().expect("cwd"));
    assert!(misma_ruta(&cwd, &raiz_wt), "{}", cwd.display());
    assert!(!misma_ruta(&cwd, &repo));

    // El primer checkpoint se toma después de la preparación y no guarda lo
    // copiado, que git ignora.
    let cp = almacen
        .lock()
        .expect("lock")
        .checkpoint_de_turno(turno)
        .expect("consulta")
        .expect("checkpoint del primer turno");
    for copiado in ["local.txt", "config/dev.env"] {
        let objeto = format!("{}:{copiado}", cp.commit);
        let salida = git_salida(&repo, &["cat-file", "-e", &objeto]);
        assert!(!salida.status.success(), "{copiado} llegó al checkpoint");
    }
    assert_eq!(cantidad_checkpoints(&almacen, hilo), 1);

    // El checkout del usuario no cambia.
    assert_eq!(git(&repo, &["status", "--porcelain"]), estado_antes);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_antes);
    assert_eq!(
        fs::read_to_string(repo.join("local.txt")).expect("leer"),
        "valor local"
    );
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn entorno_minimo_y_stdin_cerrado() {
    const VAR: &str = "CARGO_MANIFEST_DIR";
    assert!(std::env::var_os(VAR).is_some(), "el host debe tenerla");
    let p = json!({
        "comandos": [
            { "argv": [eco(), "env", VAR, "PATH"] },
            { "argv": [eco(), "eco"], "plazo_segundos": 20 }
        ]
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    turno_completo(&mut motor).await;

    let resultado = motor.preparacion().expect("resultado");
    let env: Value =
        serde_json::from_str(resultado.comandos[0].stdout.trim()).expect("salida JSON de env");
    assert!(env[VAR].is_null(), "variable del host filtrada: {env}");
    assert!(env["PATH"].is_string(), "PATH debe llegar: {env}");
    // `eco` termina solo cuando su stdin se cierra.
    assert_eq!(resultado.comandos[1].codigo, Some(0));
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn reutilizar_un_worktree_no_repite_la_preparacion() {
    let (tmp, repo) = repo_con_preparacion(Some(&preparacion_que_falla()));
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    // El worktree se crea sin confianza, así que la preparación no corre.
    let mut primero = motor_nuevo(&almacen, proyecto, &base, false);
    let hilo = primero.hilo_id();
    turno_completo(&mut primero).await;
    let _ = con_limite(primero.cerrar()).await.expect("cerrar");

    // Al reabrir el hilo con confianza se reutiliza: no se prepara de nuevo.
    let mut segundo = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(),
        opciones(&base, true),
    )
    .expect("preparar motor");
    turno_completo(&mut segundo).await;
    assert!(segundo.preparacion().is_none());
    assert_eq!(cantidad_worktrees(&repo), 2);
    let _ = con_limite(segundo.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn adoptar_un_worktree_existente_no_ejecuta_la_preparacion() {
    let (tmp, repo) = repo_con_preparacion(Some(&preparacion_que_falla()));
    let base = tmp.path().join("worktrees");
    fs::create_dir_all(&base).expect("crear base");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    let hilo = HiloId::nuevo();
    almacen
        .lock()
        .expect("lock")
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "Hilo".to_owned(),
                proveedor: "claude".to_owned(),
            },
            Instante(2),
        )
        .expect("crear hilo");
    let ruta = canonica(&base)
        .join(hilo.to_string().to_lowercase())
        .to_string_lossy()
        .into_owned();
    let rama = format!("aether/{hilo}").to_lowercase();
    git(
        &repo,
        &["worktree", "add", "-b", &rama, "--", &ruta, "HEAD"],
    );

    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(),
        opciones(&base, true),
    )
    .expect("preparar motor");
    turno_completo(&mut motor).await;
    assert!(motor.preparacion().is_none());
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn proyecto_sin_git_no_ejecuta_la_preparacion() {
    let tmp = TempDir::new().expect("directorio temporal");
    let carpeta = tmp.path().join("proyecto");
    fs::create_dir(&carpeta).expect("crear carpeta");
    fs::write(carpeta.join("fixture.ndjson"), fixture_simple()).expect("escribir fixture");
    escribir_preparacion(&carpeta, &preparacion_que_falla());
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&carpeta);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    turno_completo(&mut motor).await;
    assert!(motor.worktree().is_none());
    assert!(motor.preparacion().is_none());
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn solo_cuenta_el_archivo_versionado() {
    let (tmp, repo) = repo_con_preparacion(None);
    // Archivo sin commitear en el checkout: no llega al worktree y no se usa.
    escribir_preparacion(&repo, &preparacion_que_falla());
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    turno_completo(&mut motor).await;
    assert!(motor.preparacion().is_none());
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

// ---------- fallos ----------

#[tokio::test]
async fn fallo_de_un_comando_deja_el_worktree_y_no_inicia_el_turno() {
    let p = json!({
        "comandos": [
            { "argv": [eco(), "salir", "7"] },
            { "argv": [eco(), "cwd"] }
        ]
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    let hilo = motor.hilo_id();
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    let texto = match &r {
        Err(e) => e.to_string(),
        Ok(_) => String::new(),
    };
    match error_de_preparacion(r) {
        ErrorPreparacion::Fallo { comando } => {
            assert_eq!(comando.codigo, Some(7));
            assert_eq!(comando.argv, vec![eco(), "salir".into(), "7".into()]);
        }
        otro => panic!("se esperaba Fallo: {otro:?}"),
    }
    assert!(texto.contains("salir"), "{texto}");

    // El worktree queda creado y persistido; no hay mensaje, turno ni agente.
    let wt = motor.worktree().expect("worktree").clone();
    assert!(Path::new(&wt.ruta).is_dir());
    assert_eq!(cantidad_worktrees(&repo), 2);
    assert!(
        almacen
            .lock()
            .expect("lock")
            .worktree_de_hilo(hilo)
            .expect("consulta")
            .is_some()
    );
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
    assert_eq!(cantidad_checkpoints(&almacen, hilo), 0);
    assert!(!motor.sesion_activa());
    assert!(motor.turno_activo().is_none());

    // El siguiente mensaje sigue en el mismo worktree sin repetir la preparación.
    turno_completo(&mut motor).await;
    assert_eq!(motor.worktree(), Some(&wt));
    assert_eq!(cantidad_worktrees(&repo), 2);
    assert_eq!(cantidad_checkpoints(&almacen, hilo), 1);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn comando_que_agota_su_plazo_se_mata() {
    let p = json!({
        "comandos": [ { "argv": [eco(), "terco"], "plazo_segundos": 1 } ]
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    let hilo = motor.hilo_id();
    let inicio = Instant::now();
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(inicio.elapsed() < Duration::from_secs(20));
    match error_de_preparacion(r) {
        ErrorPreparacion::TiempoAgotado { comando, plazo } => {
            assert_eq!(plazo, Duration::from_secs(1));
            assert_eq!(comando.argv[1], "terco");
        }
        otro => panic!("se esperaba TiempoAgotado: {otro:?}"),
    }
    assert!(motor.worktree().is_some());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
}

#[tokio::test]
async fn salida_capturada_con_tope() {
    let p = json!({
        "comandos": [
            { "argv": [eco(), "muchas", "5000"] },
            { "argv": [eco(), "stderr", "500000"] }
        ]
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    turno_completo(&mut motor).await;

    let resultado = motor.preparacion().expect("resultado");
    let muchas = &resultado.comandos[0];
    assert_eq!(muchas.codigo, Some(0));
    assert!(muchas.truncada);
    assert!(muchas.stdout.len() <= MAX_BYTES_SALIDA_PREPARACION);
    assert!(!muchas.stdout.is_empty());
    let errores = &resultado.comandos[1];
    assert_eq!(errores.codigo, Some(0));
    assert!(errores.stderr.len() <= MAX_BYTES_SALIDA_PREPARACION);
    assert!(errores.stderr.ends_with("FIN"), "se conserva el final");
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn configuracion_invalida_en_el_repo_no_ejecuta_nada() {
    let p = json!({
        "copiar": ["local.txt"],
        "comandos": [ { "argv": [eco(), "salir", "0"] } ],
        "desconocida": true
    });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    fs::write(repo.join("local.txt"), "x").expect("escribir local.txt");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(
        matches!(error_de_preparacion(r), ErrorPreparacion::Configuracion(_)),
        "se esperaba Configuracion"
    );
    let wt = motor.worktree().expect("worktree").clone();
    assert!(!Path::new(&wt.ruta).join("local.txt").exists());
}

// ---------- copia de archivos ----------

#[tokio::test]
async fn copia_omite_lo_que_falta_o_ya_esta_versionado() {
    let p = json!({ "copiar": ["no-existe.env", "a.txt"] });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    fs::write(repo.join("a.txt"), "cambiado en el checkout").expect("modificar a.txt");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    turno_completo(&mut motor).await;

    let resultado = motor.preparacion().expect("resultado");
    assert!(resultado.copiados.is_empty());
    assert_eq!(resultado.omitidos, vec!["no-existe.env", "a.txt"]);
    let wt = motor.worktree().expect("worktree").clone();
    assert_eq!(
        fs::read_to_string(Path::new(&wt.ruta).join("a.txt")).expect("leer"),
        "uno"
    );
    assert!(!Path::new(&wt.ruta).join("no-existe.env").exists());
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

/// Crea en `enlace` un enlace a la carpeta `destino` (unión en Windows, que no
/// requiere privilegios; enlace simbólico en Unix).
fn enlazar_carpeta(destino: &Path, enlace: &Path) {
    #[cfg(windows)]
    {
        let estado = Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(enlace)
            .arg(destino)
            .output()
            .expect("crear unión");
        assert!(estado.status.success(), "no se pudo crear la unión");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(destino, enlace).expect("crear enlace simbólico");
}

#[tokio::test]
async fn copia_rechaza_enlaces_que_salen_del_repo() {
    let p = json!({ "copiar": ["enlace/secreto.txt"] });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    let fuera = tmp.path().join("fuera");
    fs::create_dir(&fuera).expect("crear carpeta externa");
    fs::write(fuera.join("secreto.txt"), "no debe copiarse").expect("escribir secreto");
    enlazar_carpeta(&fuera, &repo.join("enlace"));
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    let hilo = motor.hilo_id();
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    match error_de_preparacion(r) {
        ErrorPreparacion::Copia { ruta, .. } => assert_eq!(ruta, "enlace/secreto.txt"),
        otro => panic!("se esperaba Copia: {otro:?}"),
    }
    let wt = motor.worktree().expect("worktree").clone();
    assert!(!Path::new(&wt.ruta).join("enlace").exists());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
}

#[tokio::test]
async fn copia_rechaza_archivos_que_git_no_ignora() {
    let p = json!({ "copiar": ["ignorado.env", "visible.env"] });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    ignorar(&repo, &["ignorado.env"]);
    fs::write(repo.join("ignorado.env"), "A=1").expect("escribir ignorado.env");
    fs::write(repo.join("visible.env"), "SECRETO=1").expect("escribir visible.env");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    let hilo = motor.hilo_id();
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    let texto = match &r {
        Err(e) => e.to_string(),
        Ok(_) => String::new(),
    };
    match error_de_preparacion(r) {
        ErrorPreparacion::Copia { ruta, .. } => assert_eq!(ruta, "visible.env"),
        otro => panic!("se esperaba Copia: {otro:?}"),
    }
    assert!(texto.contains(".gitignore"), "{texto}");
    // Se comprueba todo antes de copiar: tampoco llega el ignorado.
    let wt = motor.worktree().expect("worktree").clone();
    assert!(!Path::new(&wt.ruta).join("visible.env").exists());
    assert!(!Path::new(&wt.ruta).join("ignorado.env").exists());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
}

#[cfg(unix)]
#[tokio::test]
async fn copia_conserva_los_permisos_del_origen() {
    use std::os::unix::fs::PermissionsExt;
    let p = json!({ "copiar": ["privado.env", "grupo.env"] });
    let (tmp, repo) = repo_con_preparacion(Some(&p));
    ignorar(&repo, &["*.env"]);
    for (nombre, modo) in [("privado.env", 0o600), ("grupo.env", 0o640)] {
        let ruta = repo.join(nombre);
        fs::write(&ruta, "CLAVE=1").expect("escribir origen");
        fs::set_permissions(&ruta, fs::Permissions::from_mode(modo)).expect("permisos");
    }
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = motor_nuevo(&almacen, proyecto, &base, true);
    turno_completo(&mut motor).await;

    let wt = motor.worktree().expect("worktree").clone();
    for (nombre, modo) in [("privado.env", 0o600), ("grupo.env", 0o640)] {
        let meta = fs::metadata(Path::new(&wt.ruta).join(nombre)).expect("destino");
        assert_eq!(meta.permissions().mode() & 0o777, modo, "{nombre}");
    }
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

// ---------- formato del archivo ----------

#[test]
fn configuracion_valida_se_interpreta() {
    let vacia = ConfigPreparacion::desde_json("{}").expect("objeto vacío");
    assert!(vacia.copiar.is_empty());
    assert!(vacia.comandos.is_empty());

    let c = ConfigPreparacion::desde_json(
        r#"{
            "copiar": [".env", "config\\dev.env"],
            "comandos": [
                { "argv": ["npm", "ci"] },
                { "argv": ["cargo", "fetch"], "plazo_segundos": 120 }
            ]
        }"#,
    )
    .expect("configuración válida");
    assert_eq!(c.copiar, vec![".env", "config/dev.env"]);
    assert_eq!(c.comandos.len(), 2);
    assert_eq!(c.comandos[0].argv, vec!["npm", "ci"]);
    assert_eq!(c.comandos[0].plazo, PLAZO_COMANDO_DEFECTO);
    assert_eq!(c.comandos[1].plazo, Duration::from_secs(120));
    assert!(PLAZO_COMANDO_DEFECTO <= PLAZO_COMANDO_MAXIMO);
}

#[test]
fn configuracion_invalida_se_rechaza() {
    let muchos_comandos = json!({
        "comandos": vec![json!({ "argv": ["npm", "ci"] }); MAX_COMANDOS_PREPARACION + 1]
    })
    .to_string();
    let muchas_copias = json!({
        "copiar": (0..=MAX_ARCHIVOS_COPIADOS).map(|i| format!("f{i}.env")).collect::<Vec<_>>()
    })
    .to_string();
    let enorme = format!(
        r#"{{"copiar": [".env"], "relleno": "{}"}}"#,
        "x".repeat(MAX_BYTES_ARCHIVO_PREPARACION)
    );
    let casos: Vec<(&str, String)> = vec![
        ("no es JSON", "{".to_owned()),
        ("raíz no objeto", "[]".to_owned()),
        ("clave desconocida", r#"{"otra": 1}"#.to_owned()),
        ("comandos no lista", r#"{"comandos": {}}"#.to_owned()),
        (
            "clave desconocida en comando",
            r#"{"comandos": [{"argv": ["a"], "shell": true}]}"#.to_owned(),
        ),
        ("argv vacío", r#"{"comandos": [{"argv": []}]}"#.to_owned()),
        ("sin argv", r#"{"comandos": [{}]}"#.to_owned()),
        (
            "programa vacío",
            r#"{"comandos": [{"argv": [""]}]}"#.to_owned(),
        ),
        (
            "argv no texto",
            r#"{"comandos": [{"argv": ["a", 1]}]}"#.to_owned(),
        ),
        (
            "argv como cadena",
            r#"{"comandos": [{"argv": "npm ci"}]}"#.to_owned(),
        ),
        (
            "programa relativo",
            r#"{"comandos": [{"argv": ["scripts/setup.cmd"]}]}"#.to_owned(),
        ),
        (
            "programa relativo con punto",
            r#"{"comandos": [{"argv": ["./setup.sh"]}]}"#.to_owned(),
        ),
        (
            "plazo cero",
            r#"{"comandos": [{"argv": ["a"], "plazo_segundos": 0}]}"#.to_owned(),
        ),
        (
            "plazo excesivo",
            format!(
                r#"{{"comandos": [{{"argv": ["a"], "plazo_segundos": {}}}]}}"#,
                PLAZO_COMANDO_MAXIMO.as_secs() + 1
            ),
        ),
        (
            "plazo no entero",
            r#"{"comandos": [{"argv": ["a"], "plazo_segundos": 1.5}]}"#.to_owned(),
        ),
        ("copiar no lista", r#"{"copiar": ".env"}"#.to_owned()),
        ("copiar vacía", r#"{"copiar": [""]}"#.to_owned()),
        (
            "copiar con ..",
            r#"{"copiar": ["../fuera.env"]}"#.to_owned(),
        ),
        (
            "copiar con .. interno",
            r#"{"copiar": ["a/../b.env"]}"#.to_owned(),
        ),
        ("copiar con punto", r#"{"copiar": ["./a.env"]}"#.to_owned()),
        (
            "copiar absoluta unix",
            r#"{"copiar": ["/etc/passwd"]}"#.to_owned(),
        ),
        (
            "copiar absoluta windows",
            r#"{"copiar": ["C:\\x.env"]}"#.to_owned(),
        ),
        (
            "copiar relativa a unidad",
            r#"{"copiar": ["C:x.env"]}"#.to_owned(),
        ),
        (
            "copiar UNC",
            r#"{"copiar": ["\\\\srv\\c\\x.env"]}"#.to_owned(),
        ),
        ("copiar a .git", r#"{"copiar": [".git/config"]}"#.to_owned()),
        (
            "copiar a .git interno",
            r#"{"copiar": ["sub/.git/config"]}"#.to_owned(),
        ),
        (
            "copiar a .Git interno",
            r#"{"copiar": ["a\\b\\.Git\\hooks\\x"]}"#.to_owned(),
        ),
        (
            "copiar a .GIT",
            r#"{"copiar": [".GIT/hooks/pre-commit"]}"#.to_owned(),
        ),
        (
            "copiar repetida",
            r#"{"copiar": [".env", ".env"]}"#.to_owned(),
        ),
        ("demasiados comandos", muchos_comandos),
        ("demasiadas copias", muchas_copias),
        ("archivo demasiado grande", enorme),
    ];
    for (nombre, texto) in casos.into_iter().chain(casos_invalidos_de_plataforma()) {
        match ConfigPreparacion::desde_json(&texto) {
            Err(ErrorPreparacion::Configuracion(_)) => {}
            otro => panic!("{nombre}: se esperaba Configuracion, se obtuvo {otro:?}"),
        }
    }
}

/// Casos que solo se rechazan en Windows: rutas de programa relativas a unidad,
/// UNC o de dispositivo, y nombres cortos 8.3 que pueden apuntar a `.git`.
fn casos_invalidos_de_plataforma() -> Vec<(&'static str, String)> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let programas = [
        ("programa relativo a unidad", "C:setup.exe"),
        ("programa UNC", r"\\srv\c\setup.exe"),
        ("programa UNC con /", "//srv/c/setup.exe"),
        ("programa verbatim", r"\\?\C:\setup.exe"),
        ("programa de dispositivo", r"\\.\C:\setup.exe"),
        ("programa con flujo alterno", r"C:\setup.exe:flujo"),
    ];
    let copias = [
        ("copiar nombre corto de .git", "GIT~1/config"),
        ("copiar nombre corto en minúsculas", "sub/git~2/config"),
    ];
    programas
        .into_iter()
        .map(|(n, p)| (n, json!({ "comandos": [ { "argv": [p] } ] }).to_string()))
        .chain(
            copias
                .into_iter()
                .map(|(n, c)| (n, json!({ "copiar": [c] }).to_string())),
        )
        .collect()
}

#[cfg(windows)]
#[test]
fn programa_con_ruta_de_unidad_absoluta_se_acepta() {
    for p in [r"C:\tools\setup.exe", "D:/tools/setup.exe", "setup.exe"] {
        let texto = json!({ "comandos": [ { "argv": [p] } ] }).to_string();
        let c = ConfigPreparacion::desde_json(&texto).expect(p);
        assert_eq!(c.comandos[0].argv[0], p);
    }
}

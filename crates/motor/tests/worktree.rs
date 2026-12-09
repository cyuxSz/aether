//! Pruebas del modo worktree de `MotorHilo`: worktree propio por hilo creado en el
//! primer mensaje y checkpoint de git registrado antes de cada turno.
//!
//! Usa repos git temporales (CLI `git` del sistema, sin red) y los binarios auxiliares
//! `claude_prueba` y `acp_prueba` de `aether-proveedores`. Para comprobar el directorio
//! de trabajo del agente, el fixture de Claude se pasa con una ruta relativa que solo
//! existe dentro del worktree: si el agente arranca en otra carpeta, el turno falla.

use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use aether_core::almacen::Almacen;
use aether_core::dominio::{EstadoTurno, Instante, WorktreeHilo};
use aether_core::ids::{HiloId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision};
use aether_motor::{ErrorMotor, EventoMotor, MotorHilo, OpcionesWorktree};
use aether_proveedores::acp::{AgenteAcp, ConfigAcp};
use aether_proveedores::agente::{ConfigAgente, EventoAgente};
use aether_proveedores::claude::ConfigClaude;
use tempfile::TempDir;

// ---------- binarios auxiliares ----------

static COMPILAR_BINARIOS: Once = Once::new();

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

fn ruta_binario_prueba(nombre: &str, var_override: &str) -> PathBuf {
    if let Some(ruta) = std::env::var_os(var_override) {
        let p = PathBuf::from(ruta);
        assert!(p.is_file(), "{var_override} apunta a una ruta inexistente");
        return p;
    }
    let ruta = dir_perfil_target().join(format!("{nombre}{}", std::env::consts::EXE_SUFFIX));
    if !ruta.is_file() {
        COMPILAR_BINARIOS.call_once(|| {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
            let mut cmd = Command::new(cargo);
            cmd.current_dir(raiz_workspace()).args([
                "build",
                "-p",
                "aether-proveedores",
                "--bin",
                "claude_prueba",
                "--bin",
                "acp_prueba",
            ]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let estado = cmd.status().expect("compilar binarios auxiliares");
            assert!(
                estado.success(),
                "falló la compilación de binarios auxiliares"
            );
        });
    }
    assert!(ruta.is_file(), "no se encontró {}", ruta.display());
    ruta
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
fn config_claude_relativa(seguimiento: bool) -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: ruta_binario_prueba("claude_prueba", "AETHER_BIN_CLAUDE_PRUEBA").into_os_string(),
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
    if seguimiento {
        cfg.env.push((
            OsString::from("AETHER_PRUEBA_SEGUIMIENTO"),
            OsString::from("1"),
        ));
    }
    ConfigAgente::Claude(cfg)
}

fn config_acp_eco() -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(AgenteAcp::Antigravity);
    cfg.programa = ruta_binario_prueba("acp_prueba", "AETHER_BIN_ACP_PRUEBA").into_os_string();
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("eco_args"),
    ));
    ConfigAgente::Acp(cfg)
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), f)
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

/// Corre git en `dir`, exige éxito y devuelve stdout sin espacios al final.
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

/// Directorio temporal con un repo en `proyecto/` (rama `main`, identidad local sin
/// correo) cuyo commit inicial incluye `a.txt` y `<sub>/fixture.ndjson`. El fixture
/// se borra después del árbol del repo principal: solo existe en los worktrees.
fn repo_con_fixture(sub: &str) -> (TempDir, PathBuf) {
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
    let dir_fixture = if sub.is_empty() {
        raiz.clone()
    } else {
        raiz.join(sub)
    };
    fs::create_dir_all(&dir_fixture).expect("crear subcarpeta");
    fs::write(dir_fixture.join("fixture.ndjson"), fixture_simple()).expect("escribir fixture");
    git(&raiz, &["add", "-A"]);
    git(&raiz, &["commit", "-q", "-m", "inicial"]);
    fs::remove_file(dir_fixture.join("fixture.ndjson")).expect("borrar fixture del principal");
    (tmp, raiz)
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

fn rama_esperada(hilo: HiloId) -> String {
    format!("aether/{hilo}").to_lowercase()
}

fn ruta_esperada(base: &Path, hilo: HiloId) -> String {
    canonica(base)
        .join(hilo.to_string().to_lowercase())
        .to_string_lossy()
        .into_owned()
}

// ---------- almacén ----------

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

fn worktree_de(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId) -> Option<WorktreeHilo> {
    almacen
        .lock()
        .expect("lock")
        .worktree_de_hilo(hilo)
        .expect("consultar worktree")
}

fn contar_mensajes_y_turnos(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId) -> (usize, usize) {
    let guard = almacen.lock().expect("lock");
    (
        guard.mensajes_de_hilo(hilo).expect("mensajes").len(),
        guard.turnos_de_hilo(hilo).expect("turnos").len(),
    )
}

fn opciones(base: &Path) -> OpcionesWorktree {
    OpcionesWorktree {
        directorio_base: base.to_path_buf(),
        proyecto_de_confianza: false,
    }
}

/// Bombea eventos hasta `TurnoFinalizado` y devuelve su estado.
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
        "el agente no encontró el fixture: no arrancó en el directorio esperado"
    );
    turno
}

// ---------- creación del worktree en el primer mensaje ----------

#[tokio::test]
async fn nada_se_crea_ni_se_lanza_antes_del_primer_mensaje() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    assert!(!motor.sesion_activa());
    assert!(motor.worktree().is_none());
    assert!(worktree_de(&almacen, hilo).is_none());
    assert!(!base.exists(), "el directorio base no debe crearse todavía");
    assert_eq!(cantidad_worktrees(&repo), 1);
    assert!(matches!(
        con_limite(motor.siguiente_evento()).await,
        Ok(None)
    ));
}

#[tokio::test]
async fn primer_mensaje_crea_worktree_canonico_y_lanza_el_agente_dentro() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    let head_antes = git(&repo, &["rev-parse", "HEAD"]);
    let estado_antes = git(&repo, &["status", "--porcelain"]);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    turno_completo(&mut motor).await;
    assert!(motor.sesion_activa());

    let esperado = WorktreeHilo {
        hilo,
        ruta: ruta_esperada(&base, hilo),
        rama: rama_esperada(hilo),
    };
    assert_eq!(worktree_de(&almacen, hilo), Some(esperado.clone()));
    assert_eq!(motor.worktree(), Some(&esperado));
    assert!(!esperado.ruta.starts_with(r"\\?\"), "{}", esperado.ruta);
    assert!(Path::new(&esperado.ruta).is_absolute());
    assert_eq!(esperado.rama, esperado.rama.to_lowercase());

    let ruta = Path::new(&esperado.ruta);
    assert_eq!(cantidad_worktrees(&repo), 2);
    assert_eq!(
        git(ruta, &["rev-parse", "--abbrev-ref", "HEAD"]),
        esperado.rama
    );
    assert_eq!(git(ruta, &["rev-parse", "HEAD"]), head_antes);

    // El checkout del usuario no cambia: mismo HEAD, misma rama, mismo estado.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_antes);
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(git(&repo, &["status", "--porcelain"]), estado_antes);

    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn proyecto_en_subcarpeta_del_repo_arranca_en_la_misma_subcarpeta_del_worktree() {
    let (tmp, repo) = repo_con_fixture("sub");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo.join("sub"));

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    turno_completo(&mut motor).await;
    let wt = worktree_de(&almacen, hilo).expect("worktree persistido");
    assert_eq!(wt.ruta, ruta_esperada(&base, hilo));
    assert_eq!(cantidad_worktrees(&repo), 2);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn acp_arranca_con_cwd_en_el_worktree() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo ACP",
        "antigravity",
        config_acp_eco(),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    con_limite(motor.enviar_mensaje("hola"))
        .await
        .expect("enviar mensaje");
    let esperado = PathBuf::from(ruta_esperada(&base, hilo));

    let mut visto = false;
    for _ in 0..20 {
        let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") else {
            break;
        };
        if let EventoMotor::Agente(EventoAgente::Otro(v)) = ev
            && v["method"] == "prueba/args"
        {
            let cwd = PathBuf::from(v["params"]["cwd"].as_str().expect("cwd"));
            let cwd_sesion = PathBuf::from(v["params"]["sessionCwd"].as_str().expect("sessionCwd"));
            assert_eq!(canonica(&cwd), esperado);
            assert_eq!(canonica(&cwd_sesion), esperado);
            visto = true;
            break;
        }
    }
    assert!(visto, "no llegó prueba/args");
    let _ = con_limite(motor.cancelar()).await;
}

#[tokio::test]
async fn mensaje_invalido_no_crea_worktree_ni_lanza_el_agente() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    let r = con_limite(motor.enviar_mensaje("   ")).await;
    assert!(
        matches!(
            r,
            Err(ErrorMotor::Decision(ErrorDecision::ContenidoVacio { .. }))
        ),
        "{r:?}"
    );
    assert!(!motor.sesion_activa());
    assert!(worktree_de(&almacen, hilo).is_none());
    assert!(!base.exists());
    assert_eq!(cantidad_worktrees(&repo), 1);
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
}

#[tokio::test]
async fn proyecto_sin_git_corre_en_su_carpeta_sin_worktree_ni_checkpoints() {
    let tmp = TempDir::new().expect("directorio temporal");
    let carpeta = tmp.path().join("proyecto");
    fs::create_dir(&carpeta).expect("crear carpeta");
    fs::write(carpeta.join("fixture.ndjson"), fixture_simple()).expect("escribir fixture");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&carpeta);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    let turno = turno_completo(&mut motor).await;
    assert!(worktree_de(&almacen, hilo).is_none());
    assert!(motor.worktree().is_none());
    {
        let guard = almacen.lock().expect("lock");
        assert!(
            guard
                .checkpoint_de_turno(turno)
                .expect("consulta")
                .is_none()
        );
        assert!(
            guard
                .checkpoints_de_hilo(hilo)
                .expect("consulta")
                .is_empty()
        );
    }
    assert!(!base.join(hilo.to_string()).exists());
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn worktree_creado_en_git_pero_sin_persistir_se_adopta() {
    let (tmp, repo) = repo_con_fixture("");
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

    // Estado tras una caída entre crear el worktree y persistirlo.
    let ruta = ruta_esperada(&base, hilo);
    let rama = rama_esperada(hilo);
    git(
        &repo,
        &["worktree", "add", "-b", &rama, "--", &ruta, "HEAD"],
    );
    assert_eq!(cantidad_worktrees(&repo), 2);

    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("preparar motor con worktree");
    turno_completo(&mut motor).await;

    assert_eq!(
        worktree_de(&almacen, hilo),
        Some(WorktreeHilo { hilo, ruta, rama })
    );
    assert_eq!(cantidad_worktrees(&repo), 2);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn directorio_base_relativo_o_dentro_del_repo_se_rechaza() {
    let (_tmp, repo) = repo_con_fixture("");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let r = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(Path::new("worktrees")),
    );
    assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "relativo");

    let dentro = repo.join(".aether-worktrees");
    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&dentro),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
    assert!(!motor.sesion_activa());
    assert!(worktree_de(&almacen, hilo).is_none());
    assert_eq!(cantidad_worktrees(&repo), 1);
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
}

#[cfg(windows)]
#[tokio::test]
async fn ruta_canonica_no_depende_de_la_forma_del_directorio_base() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("Worktrees");
    fs::create_dir_all(&base).expect("crear base");
    let canon = canonica(&base).to_string_lossy().into_owned();
    let variantes = [
        PathBuf::from(canon.to_uppercase()),
        PathBuf::from(canon.to_lowercase()),
        PathBuf::from(format!(r"\\?\{canon}")),
        PathBuf::from(canon.replace('\\', "/")),
    ];
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    for variante in variantes {
        let mut motor = MotorHilo::crear_con_worktree(
            Arc::clone(&almacen),
            proyecto,
            "Hilo",
            "claude",
            config_claude_relativa(false),
            opciones(&variante),
        )
        .expect("crear motor con worktree");
        let hilo = motor.hilo_id();
        turno_completo(&mut motor).await;
        let wt = worktree_de(&almacen, hilo).expect("worktree persistido");
        assert_eq!(
            wt.ruta,
            ruta_esperada(&base, hilo),
            "{}",
            variante.display()
        );
        assert!(wt.ruta.starts_with(&canon), "{}", wt.ruta);
        let _ = con_limite(motor.cerrar()).await.expect("cerrar");
    }
}

// ---------- checkpoint por turno ----------

#[tokio::test]
async fn cada_turno_registra_su_checkpoint_junto_con_el_turno() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    let estado_antes = git(&repo, &["status", "--porcelain"]);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(true),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();

    let turno1 = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar turno 1");
    // El checkpoint queda registrado en cuanto el turno empieza.
    let cp1 = almacen
        .lock()
        .expect("lock")
        .checkpoint_de_turno(turno1)
        .expect("consulta")
        .expect("checkpoint del turno 1");
    assert_eq!(
        completar_turno(&mut motor, turno1).await,
        EstadoTurno::Completado
    );

    // El agente cambia el worktree durante el turno 1.
    let ruta = PathBuf::from(worktree_de(&almacen, hilo).expect("worktree").ruta);
    fs::write(ruta.join("nuevo.txt"), "cambio").expect("escribir en el worktree");

    let turno2 = con_limite(motor.enviar_mensaje("otra"))
        .await
        .expect("enviar turno 2");
    assert_eq!(
        completar_turno(&mut motor, turno2).await,
        EstadoTurno::Completado
    );

    let (cp2, todos) = {
        let guard = almacen.lock().expect("lock");
        let cp2 = guard
            .checkpoint_de_turno(turno2)
            .expect("consulta")
            .expect("checkpoint del turno 2");
        let todos = guard.checkpoints_de_hilo(hilo).expect("consulta");
        (cp2, todos)
    };

    assert_eq!(todos, vec![cp1.clone(), cp2.clone()]);
    for (cp, turno, numero) in [(&cp1, turno1, 1), (&cp2, turno2, 2)] {
        assert_eq!(cp.turno, turno);
        assert_eq!(cp.hilo, hilo);
        assert_eq!(cp.numero, numero);
        assert_eq!(
            cp.referencia,
            format!("refs/aether/checkpoints/{hilo}/{numero}")
        );
        assert_eq!(git(&repo, &["rev-parse", &cp.referencia]), cp.commit);
    }
    // Cada checkpoint guarda el árbol de antes de su turno.
    let en_cp = |commit: &str| {
        git_salida(&repo, &["cat-file", "-e", &format!("{commit}:nuevo.txt")])
            .status
            .success()
    };
    assert!(!en_cp(&cp1.commit));
    assert!(en_cp(&cp2.commit));

    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(git(&repo, &["status", "--porcelain"]), estado_antes);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn reabrir_hilo_reutiliza_su_worktree() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();
    turno_completo(&mut motor).await;
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
    drop(motor);
    let wt = worktree_de(&almacen, hilo).expect("worktree persistido");

    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("preparar motor con worktree");
    assert!(!motor.sesion_activa());
    assert_eq!(motor.worktree(), Some(&wt));
    turno_completo(&mut motor).await;

    assert_eq!(worktree_de(&almacen, hilo), Some(wt));
    assert_eq!(cantidad_worktrees(&repo), 2);
    let numeros: Vec<u32> = almacen
        .lock()
        .expect("lock")
        .checkpoints_de_hilo(hilo)
        .expect("consulta")
        .into_iter()
        .map(|c| c.numero)
        .collect();
    assert_eq!(numeros, vec![1, 2]);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn relanzar_tras_inactividad_sigue_en_el_worktree() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();
    turno_completo(&mut motor).await;

    let plazo = aether_motor::PLAZO_INACTIVIDAD_DEFECTO;
    let r = con_limite(motor.cerrar_si_inactivo_en(motor.ultima_actividad() + plazo, plazo)).await;
    assert!(matches!(r, Ok(Some(_))), "{r:?}");
    assert!(!motor.sesion_activa());

    turno_completo(&mut motor).await;
    assert_eq!(cantidad_worktrees(&repo), 2);
    let n = almacen
        .lock()
        .expect("lock")
        .checkpoints_de_hilo(hilo)
        .expect("consulta")
        .len();
    assert_eq!(n, 2);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

#[tokio::test]
async fn fallo_del_checkpoint_impide_el_turno_y_se_devuelve() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();
    turno_completo(&mut motor).await;
    let plazo = aether_motor::PLAZO_INACTIVIDAD_DEFECTO;
    let r = con_limite(motor.cerrar_si_inactivo_en(motor.ultima_actividad() + plazo, plazo)).await;
    assert!(matches!(r, Ok(Some(_))), "{r:?}");

    // El worktree deja de ser un repo válido: git no puede tomar el checkpoint.
    let ruta = PathBuf::from(worktree_de(&almacen, hilo).expect("worktree").ruta);
    fs::write(ruta.join(".git"), "no es un repo\n").expect("romper el worktree");
    let antes = contar_mensajes_y_turnos(&almacen, hilo);

    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(matches!(r, Err(ErrorMotor::Git(_))), "{r:?}");
    assert!(motor.turno_activo().is_none());
    assert!(!motor.sesion_activa(), "el agente no debe relanzarse");
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), antes);
    let guard = almacen.lock().expect("lock");
    assert!(guard.turno_activo(hilo).expect("consulta").is_none());
    assert_eq!(guard.checkpoints_de_hilo(hilo).expect("consulta").len(), 1);
}

#[tokio::test]
async fn fallo_del_checkpoint_en_el_primer_mensaje_no_lanza_el_agente() {
    let tmp = TempDir::new().expect("directorio temporal");
    let (_tmp_repo, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let falso = tmp.path().join("no-es-worktree");
    fs::create_dir(&falso).expect("crear carpeta");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    let hilo = HiloId::nuevo();
    {
        let mut guard = almacen.lock().expect("lock");
        guard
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
        // Worktree persistido cuya carpeta ya no es un repo git.
        guard
            .ejecutar(
                Comando::AsignarWorktree {
                    hilo,
                    ruta: canonica(&falso).to_string_lossy().into_owned(),
                    rama: rama_esperada(hilo),
                },
                Instante(3),
            )
            .expect("asignar worktree");
    }

    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("preparar motor con worktree");
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(matches!(r, Err(ErrorMotor::Git(_))), "{r:?}");
    assert!(!motor.sesion_activa());
    assert!(motor.turno_activo().is_none());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
    assert_eq!(cantidad_worktrees(&repo), 1);
}

// ---------- fallos de git y worktrees persistidos ----------

fn crear_hilo(almacen: &Arc<Mutex<Almacen>>, proyecto: ProyectoId) -> HiloId {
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
    hilo
}

fn asignar_worktree(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId, ruta: &str, rama: &str) {
    almacen
        .lock()
        .expect("lock")
        .ejecutar(
            Comando::AsignarWorktree {
                hilo,
                ruta: ruta.to_owned(),
                rama: rama.to_owned(),
            },
            Instante(3),
        )
        .expect("asignar worktree");
}

#[tokio::test]
async fn repo_roto_falla_cerrado_y_no_corre_en_el_checkout() {
    let (tmp, repo) = repo_con_fixture("");
    // Si el agente arrancara en el checkout del usuario, el turno funcionaría.
    fs::write(repo.join("fixture.ndjson"), fixture_simple()).expect("restaurar fixture");
    let config = repo.join(".git").join("config");
    let mut texto = fs::read_to_string(&config).expect("leer config");
    texto.push_str("\n[core\nroto\n");
    fs::write(&config, texto).expect("romper config");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(matches!(r, Err(ErrorMotor::Git(_))), "{r:?}");
    assert!(!motor.sesion_activa(), "el agente no debe lanzarse");
    assert!(motor.turno_activo().is_none());
    assert!(motor.worktree().is_none());
    assert!(worktree_de(&almacen, hilo).is_none());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
    assert!(!base.exists());
}

#[tokio::test]
async fn fallo_al_persistir_quita_el_worktree_y_la_rama_creados() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    let hilo = crear_hilo(&almacen, proyecto);
    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("preparar motor con worktree");
    // Otro proceso persiste un worktree distinto para el hilo antes del envío.
    let otra = canonica(tmp.path())
        .join("otro")
        .to_string_lossy()
        .into_owned();
    asignar_worktree(&almacen, hilo, &otra, "aether/otro");

    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(
        matches!(
            r,
            Err(ErrorMotor::Decision(ErrorDecision::WorktreeYaAsignado(h))) if h == hilo
        ),
        "{r:?}"
    );
    assert!(!motor.sesion_activa());
    assert_eq!(cantidad_worktrees(&repo), 1);
    assert!(!Path::new(&ruta_esperada(&base, hilo)).exists());
    assert_eq!(
        git(&repo, &["branch", "--list", &rama_esperada(hilo)]),
        "",
        "la rama creada debe borrarse"
    );
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
}

#[tokio::test]
async fn worktree_persistido_por_otro_motor_se_adopta_sin_borrarlo() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    fs::create_dir_all(&base).expect("crear base");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);
    let hilo = crear_hilo(&almacen, proyecto);
    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(false),
        opciones(&base),
    )
    .expect("preparar motor con worktree");
    // Otro motor del mismo hilo persistió ya el worktree canónico.
    let ruta = ruta_esperada(&base, hilo);
    let rama = rama_esperada(hilo);
    asignar_worktree(&almacen, hilo, &ruta, &rama);

    turno_completo(&mut motor).await;
    let esperado = WorktreeHilo { hilo, ruta, rama };
    assert_eq!(motor.worktree(), Some(&esperado));
    assert_eq!(worktree_de(&almacen, hilo), Some(esperado.clone()));
    assert!(Path::new(&esperado.ruta).exists());
    assert_eq!(cantidad_worktrees(&repo), 2);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

/// Prepara un hilo cuyo worktree persistido apunta a `ruta` y comprueba que el
/// primer mensaje falla con un error de git sin checkpoint ni agente.
async fn worktree_persistido_rechazado(repo: &Path, base: &Path, ruta: &Path) {
    let (almacen, proyecto) = almacen_con_proyecto(repo);
    let hilo = crear_hilo(&almacen, proyecto);
    let ruta = canonica(ruta).to_string_lossy().into_owned();
    asignar_worktree(&almacen, hilo, &ruta, &rama_esperada(hilo));

    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_relativa(false),
        opciones(base),
    )
    .expect("preparar motor con worktree");
    let r = con_limite(motor.enviar_mensaje("responde listo")).await;
    assert!(matches!(r, Err(ErrorMotor::Git(_))), "{ruta}: {r:?}");
    assert!(!motor.sesion_activa(), "{ruta}: el agente no debe lanzarse");
    assert!(motor.turno_activo().is_none());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
    assert!(
        almacen
            .lock()
            .expect("lock")
            .checkpoints_de_hilo(hilo)
            .expect("consulta")
            .is_empty()
    );
}

#[tokio::test]
async fn worktree_persistido_que_no_es_worktree_del_proyecto_se_rechaza() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");

    // Carpeta dentro del checkout: git la resuelve al repo del proyecto.
    let dentro = repo.join("sub");
    fs::create_dir(&dentro).expect("crear subcarpeta");
    fs::write(dentro.join("fixture.ndjson"), fixture_simple()).expect("escribir fixture");
    worktree_persistido_rechazado(&repo, &base, &dentro).await;

    // Repo independiente: es su propia raíz, pero no es worktree del proyecto.
    let ajeno = tmp.path().join("ajeno");
    fs::create_dir(&ajeno).expect("crear repo ajeno");
    git(&ajeno, &["init", "-q", "--initial-branch=main"]);
    fs::write(ajeno.join("fixture.ndjson"), fixture_simple()).expect("escribir fixture");
    worktree_persistido_rechazado(&repo, &base, &ajeno).await;

    assert_eq!(git(&repo, &["for-each-ref", "refs/aether"]), "");
    assert_eq!(git(&ajeno, &["for-each-ref", "refs/aether"]), "");
    assert_eq!(cantidad_worktrees(&repo), 1);
}

// ---------- modo normal ----------

#[tokio::test]
async fn sin_opcion_de_worktree_el_motor_no_toca_git() {
    let (_tmp, repo) = repo_con_fixture("");
    let fixture = repo.join("fixture.ndjson");
    fs::write(&fixture, fixture_simple()).expect("restaurar fixture");
    let estado_antes = git(&repo, &["status", "--porcelain"]);
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut cfg = config_claude_relativa(false);
    if let ConfigAgente::Claude(c) = &mut cfg {
        c.cwd = Some(repo.clone());
    }
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        cfg,
    ))
    .await
    .expect("crear e iniciar motor");
    let hilo = motor.hilo_id();
    turno_completo(&mut motor).await;

    assert!(motor.worktree().is_none());
    assert!(worktree_de(&almacen, hilo).is_none());
    assert!(
        almacen
            .lock()
            .expect("lock")
            .checkpoints_de_hilo(hilo)
            .expect("consulta")
            .is_empty()
    );
    assert_eq!(cantidad_worktrees(&repo), 1);
    assert_eq!(git(&repo, &["for-each-ref", "refs/aether"]), "");
    assert_eq!(git(&repo, &["status", "--porcelain"]), estado_antes);
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

/// Claude relativo al worktree que además registra los argumentos de cada arranque.
fn config_claude_con_registro(registro: &Path) -> ConfigAgente {
    let mut config = config_claude_relativa(false);
    if let ConfigAgente::Claude(c) = &mut config {
        c.env.push((
            OsString::from("AETHER_PRUEBA_REGISTRO_ARGS"),
            registro.as_os_str().to_owned(),
        ));
    }
    config
}

fn arranques(registro: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(registro)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("línea JSON");
            serde_json::from_value(v["args"].clone()).expect("argumentos")
        })
        .collect()
}

fn reanuda_con(args: &[String], id: &str) -> bool {
    args.windows(2).any(|w| w[0] == "--resume" && w[1] == id)
}

#[tokio::test]
async fn worktree_guarda_la_sesion_y_la_reanuda_en_el_worktree() {
    let (tmp, repo) = repo_con_fixture("");
    let base = tmp.path().join("worktrees");
    let registro = tmp.path().join("args.ndjson");
    let (almacen, proyecto) = almacen_con_proyecto(&repo);

    let mut motor = MotorHilo::crear_con_worktree(
        Arc::clone(&almacen),
        proyecto,
        "Hilo",
        "claude",
        config_claude_con_registro(&registro),
        opciones(&base),
    )
    .expect("crear motor con worktree");
    let hilo = motor.hilo_id();
    assert!(
        almacen
            .lock()
            .expect("lock")
            .sesion_de_hilo(hilo)
            .expect("consulta")
            .is_none()
    );
    turno_completo(&mut motor).await;
    let guardada = almacen
        .lock()
        .expect("lock")
        .sesion_de_hilo(hilo)
        .expect("consulta")
        .expect("sesión guardada tras el primer turno");
    assert_eq!(guardada.tipo, "claude");

    // Pausa por inactividad: la sesión relanzada reanuda y sigue en el worktree
    // (el fixture relativo solo existe allí).
    let plazo = aether_motor::PLAZO_INACTIVIDAD_DEFECTO;
    let r = con_limite(motor.cerrar_si_inactivo_en(motor.ultima_actividad() + plazo, plazo)).await;
    assert!(matches!(r, Ok(Some(_))), "{r:?}");
    turno_completo(&mut motor).await;
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");

    // Un motor nuevo sobre el mismo hilo lanza con la sesión guardada.
    let mut motor = MotorHilo::preparar_con_worktree(
        Arc::clone(&almacen),
        hilo,
        config_claude_con_registro(&registro),
        opciones(&base),
    )
    .expect("preparar motor");
    turno_completo(&mut motor).await;
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");

    let llamadas = arranques(&registro);
    assert_eq!(llamadas.len(), 3, "{llamadas:?}");
    assert!(!llamadas[0].iter().any(|a| a == "--resume"), "{llamadas:?}");
    assert!(
        reanuda_con(&llamadas[1], &guardada.session_id),
        "{llamadas:?}"
    );
    assert!(
        reanuda_con(&llamadas[2], &guardada.session_id),
        "{llamadas:?}"
    );
    assert_eq!(cantidad_worktrees(&repo), 2);
}

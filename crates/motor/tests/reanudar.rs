//! Reanudacion de la sesion del CLI tras cerrar la aplicacion.
//!
//! Usa los binarios auxiliares `claude_prueba` y `acp_prueba` de
//! `aether-proveedores`, sin invocar agentes reales.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use aether_core::almacen::{Almacen, SesionGuardada};
use aether_core::dominio::{EstadoTurno, Instante};
use aether_core::ids::{AprobacionId, HiloId, ProyectoId, TurnoId};
use aether_core::orquestador::Comando;
use aether_motor::{ErrorMotor, EventoMotor, MotorHilo};
use aether_proveedores::acp::{AgenteAcp, ConfigAcp};
use aether_proveedores::agente::ConfigAgente;
use aether_proveedores::claude::ConfigClaude;

/// Identificador de sesion que emite el fixture `simple.ndjson`.
const SID: &str = "00000000-0000-4000-8000-000000000003";

static COMPILAR_BINARIOS: Once = Once::new();

fn raiz_workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("raiz del workspace")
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
        return PathBuf::from(ruta);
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
                "fallo la compilacion de binarios auxiliares"
            );
        });
    }
    assert!(
        ruta.is_file(),
        "falta el binario auxiliar {}",
        ruta.display()
    );
    ruta
}

fn fixture(partes: &[&str]) -> PathBuf {
    let mut ruta = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("proveedores")
        .join("tests")
        .join("fixtures");
    for p in partes {
        ruta = ruta.join(p);
    }
    ruta
}

/// Claude falso que reproduce `simple.ndjson` y registra sus argumentos en `registro`.
fn config_claude(registro: &Path, reanudar: Option<&str>) -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: ruta_binario_prueba("claude_prueba", "AETHER_BIN_CLAUDE_PRUEBA").into_os_string(),
        reanudar: reanudar.map(str::to_owned),
        ..ConfigClaude::default()
    };
    for (clave, valor) in [
        ("AETHER_PRUEBA_MODO", OsString::from("reproducir")),
        (
            "AETHER_PRUEBA_FIXTURE",
            fixture(&["simple.ndjson"]).into_os_string(),
        ),
        (
            "AETHER_PRUEBA_REGISTRO_ARGS",
            registro.as_os_str().to_owned(),
        ),
    ] {
        cfg.env.push((OsString::from(clave), valor));
    }
    ConfigAgente::Claude(cfg)
}

fn config_acp() -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(AgenteAcp::OpenCode);
    cfg.programa = ruta_binario_prueba("acp_prueba", "AETHER_BIN_ACP_PRUEBA").into_os_string();
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        fixture(&["acp", "opencode-simple.log"]).into_os_string(),
    ));
    ConfigAgente::Acp(cfg)
}

/// Argumentos de cada invocacion registrada, en orden.
fn invocaciones(registro: &Path) -> Vec<Vec<String>> {
    let texto = std::fs::read_to_string(registro).unwrap_or_default();
    texto
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("linea JSON");
            serde_json::from_value(v["args"].clone()).expect("lista de argumentos")
        })
        .collect()
}

fn reanuda_con(args: &[String], id: &str) -> bool {
    args.windows(2).any(|w| w[0] == "--resume" && w[1] == id)
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .expect("tiempo agotado en prueba")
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
    panic!("la sesion termino sin TurnoFinalizado");
}

/// Envia un mensaje, completa el turno y cierra el motor.
async fn turno_y_cerrar(mut motor: MotorHilo) {
    let turno = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar");
    assert_eq!(
        completar_turno(&mut motor, turno).await,
        EstadoTurno::Completado
    );
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
}

fn proyecto_y_hilo(almacen: &mut Almacen, proveedor: &str) -> (ProyectoId, HiloId) {
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar_varios(
            &[
                Comando::CrearProyecto {
                    id: proyecto,
                    nombre: "demo".to_owned(),
                    ruta: "C:/proyectos/demo".to_owned(),
                },
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo: "Reanudar".to_owned(),
                    proveedor: proveedor.to_owned(),
                },
            ],
            Instante(1),
        )
        .expect("crear proyecto e hilo");
    (proyecto, hilo)
}

fn sesion_guardada(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId) -> Option<SesionGuardada> {
    almacen
        .lock()
        .expect("lock")
        .sesion_de_hilo(hilo)
        .expect("leer sesion del hilo")
}

#[tokio::test]
async fn guarda_la_sesion_de_claude_del_hilo_al_completar_el_turno() {
    let dir = tempfile::tempdir().expect("directorio temporal");
    let registro = dir.path().join("args.ndjson");
    let mut bd = Almacen::en_memoria().expect("almacen");
    let (_, hilo) = proyecto_y_hilo(&mut bd, "claude");
    let almacen = Arc::new(Mutex::new(bd));

    let motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude(&registro, None),
    ))
    .await
    .expect("iniciar");
    assert_eq!(sesion_guardada(&almacen, hilo), None);
    turno_y_cerrar(motor).await;

    assert_eq!(
        sesion_guardada(&almacen, hilo),
        Some(SesionGuardada {
            tipo: "claude".to_owned(),
            session_id: SID.to_owned(),
        })
    );
}

#[tokio::test]
async fn guarda_la_sesion_acp_con_su_tipo() {
    let mut bd = Almacen::en_memoria().expect("almacen");
    let (_, hilo) = proyecto_y_hilo(&mut bd, "opencode");
    let almacen = Arc::new(Mutex::new(bd));

    let mut motor = con_limite(MotorHilo::iniciar(Arc::clone(&almacen), hilo, config_acp()))
        .await
        .expect("iniciar");
    let turno = con_limite(motor.enviar_mensaje("responde solo: listo"))
        .await
        .expect("enviar");
    assert_eq!(
        completar_turno(&mut motor, turno).await,
        EstadoTurno::Completado
    );
    let sid = motor.session_id().expect("session id").to_owned();
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");

    assert_eq!(
        sesion_guardada(&almacen, hilo),
        Some(SesionGuardada {
            tipo: "acp".to_owned(),
            session_id: sid,
        })
    );
}

#[tokio::test]
async fn tras_cierre_abrupto_recupera_el_turno_y_reanuda_con_resume() {
    let dir = tempfile::tempdir().expect("directorio temporal");
    let registro = dir.path().join("args.ndjson");
    let ruta_bd = dir.path().join("bd.db");

    // Primera ejecucion: un turno completo y luego un turno que queda colgado.
    let (hilo, colgado) = {
        let mut bd = Almacen::abrir(&ruta_bd).expect("abrir");
        let (_, hilo) = proyecto_y_hilo(&mut bd, "claude");
        let almacen = Arc::new(Mutex::new(bd));
        let motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude(&registro, None),
        ))
        .await
        .expect("iniciar");
        turno_y_cerrar(motor).await;

        let colgado = TurnoId::nuevo();
        let mut a = almacen.lock().expect("lock");
        a.ejecutar(Comando::IniciarTurno { id: colgado, hilo }, Instante(5))
            .expect("turno colgado");
        a.ejecutar(
            Comando::PedirAprobacion {
                id: AprobacionId::nuevo(),
                turno: colgado,
                descripcion: "Ejecutar herramienta".to_owned(),
            },
            Instante(6),
        )
        .expect("aprobacion colgada");
        (hilo, colgado)
    };

    // Segunda ejecucion sobre el mismo archivo.
    let almacen = Arc::new(Mutex::new(Almacen::abrir(&ruta_bd).expect("reabrir")));
    let r = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude(&registro, None),
    ))
    .await;
    assert!(
        matches!(r, Err(ErrorMotor::EstadoInvalido(_))),
        "{:?}",
        r.err()
    );

    let recuperados = almacen
        .lock()
        .expect("lock")
        .recuperar_turnos_colgados(Instante(10))
        .expect("recuperar");
    assert_eq!(recuperados, vec![colgado]);

    let motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude(&registro, None),
    ))
    .await
    .expect("iniciar tras recuperar");
    turno_y_cerrar(motor).await;

    let llamadas = invocaciones(&registro);
    assert_eq!(llamadas.len(), 2, "{llamadas:?}");
    assert!(!llamadas[0].iter().any(|a| a == "--resume"), "{llamadas:?}");
    assert!(reanuda_con(&llamadas[1], SID), "{:?}", llamadas[1]);
    let turnos = almacen
        .lock()
        .expect("lock")
        .turnos_de_hilo(hilo)
        .expect("turnos");
    let estados: Vec<EstadoTurno> = turnos.iter().map(|t| t.estado).collect();
    assert_eq!(
        estados,
        vec![
            EstadoTurno::Completado,
            EstadoTurno::Interrumpido,
            EstadoTurno::Completado
        ]
    );
}

#[tokio::test]
async fn reanudar_explicito_gana_y_sesion_de_otro_tipo_no_se_usa() {
    // Sesion guardada de otro tipo: Claude arranca sin --resume.
    {
        let dir = tempfile::tempdir().expect("directorio temporal");
        let registro = dir.path().join("args.ndjson");
        let mut bd = Almacen::en_memoria().expect("almacen");
        let (_, hilo) = proyecto_y_hilo(&mut bd, "claude");
        bd.guardar_sesion_hilo(hilo, "acp", "ses_000000000000000000000001", Instante(2))
            .expect("guardar");
        let almacen = Arc::new(Mutex::new(bd));
        let motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude(&registro, None),
        ))
        .await
        .expect("iniciar");
        turno_y_cerrar(motor).await;
        let llamadas = invocaciones(&registro);
        assert_eq!(llamadas.len(), 1);
        assert!(!llamadas[0].iter().any(|a| a == "--resume"), "{llamadas:?}");
        assert_eq!(
            sesion_guardada(&almacen, hilo).map(|s| (s.tipo, s.session_id)),
            Some(("claude".to_owned(), SID.to_owned()))
        );
    }

    // `reanudar` explicito en la configuracion gana sobre lo guardado.
    {
        let dir = tempfile::tempdir().expect("directorio temporal");
        let registro = dir.path().join("args.ndjson");
        let mut bd = Almacen::en_memoria().expect("almacen");
        let (_, hilo) = proyecto_y_hilo(&mut bd, "claude");
        bd.guardar_sesion_hilo(hilo, "claude", "guardada-1", Instante(2))
            .expect("guardar");
        let almacen = Arc::new(Mutex::new(bd));
        let motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude(&registro, Some("explicita-1")),
        ))
        .await
        .expect("iniciar");
        turno_y_cerrar(motor).await;
        let llamadas = invocaciones(&registro);
        assert_eq!(llamadas.len(), 1);
        assert!(reanuda_con(&llamadas[0], "explicita-1"), "{llamadas:?}");
        assert!(!reanuda_con(&llamadas[0], "guardada-1"), "{llamadas:?}");
    }
}

#[tokio::test]
async fn acp_con_sesion_guardada_arranca_una_sesion_nueva() {
    let mut bd = Almacen::en_memoria().expect("almacen");
    let (_, hilo) = proyecto_y_hilo(&mut bd, "opencode");
    bd.guardar_sesion_hilo(hilo, "acp", "ses_anterior_0001", Instante(2))
        .expect("guardar");
    let almacen = Arc::new(Mutex::new(bd));

    let mut motor = con_limite(MotorHilo::iniciar(Arc::clone(&almacen), hilo, config_acp()))
        .await
        .expect("iniciar sin reanudar");
    let turno = con_limite(motor.enviar_mensaje("responde solo: listo"))
        .await
        .expect("enviar");
    assert_eq!(
        completar_turno(&mut motor, turno).await,
        EstadoTurno::Completado
    );
    assert_ne!(motor.session_id(), Some("ses_anterior_0001"));
    let sid = motor.session_id().expect("session id").to_owned();
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");
    assert_eq!(
        sesion_guardada(&almacen, hilo).map(|s| s.session_id),
        Some(sid)
    );
}

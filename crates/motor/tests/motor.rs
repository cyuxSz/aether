//! Pruebas de integración de punta a punta y de contrato para `MotorHilo`.
//!
//! Usa `Almacen::en_memoria()` y los binarios auxiliares `claude_prueba` y
//! `acp_prueba` de `aether-proveedores`, sin invocar agentes reales.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use aether_core::almacen::Almacen;
use aether_core::dominio::{EstadoAprobacion, EstadoCuota, EstadoHilo, EstadoTurno, Instante, Rol};
use aether_core::ids::{AprobacionId, HiloId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision, Evento};
use aether_motor::{
    ErrorMotor, EventoMotor, MotorHilo, PLAZO_INACTIVIDAD_DEFECTO, PLAZO_INACTIVIDAD_MINIMO,
};
use aether_proveedores::acp::{AgenteAcp, ConfigAcp};
use aether_proveedores::agente::{
    ConfigAgente, DecisionAgente, ErrorAgente, EventoAgente, RazonFinTurno, SesionAgente,
};
use aether_proveedores::claude::ConfigClaude;
use tempfile::NamedTempFile;

static COMPILAR_BINARIOS: Once = Once::new();

/// Estado persistido de un turno, leído de SQLite (los turnos cerrados ya no están en memoria).
fn estado_turno(almacen: &Almacen, hilo: HiloId, turno: TurnoId) -> Option<EstadoTurno> {
    almacen
        .turnos_de_hilo(hilo)
        .expect("turnos del hilo")
        .into_iter()
        .find(|t| t.id == turno)
        .map(|t| t.estado)
}

/// Estado persistido de una aprobación, leído de SQLite (las decididas ya no están en memoria).
fn estado_aprobacion(
    almacen: &Almacen,
    turno: TurnoId,
    aprobacion: AprobacionId,
) -> Option<EstadoAprobacion> {
    almacen
        .aprobaciones_de_turno(turno)
        .expect("aprobaciones del turno")
        .into_iter()
        .find(|a| a.id == aprobacion)
        .map(|a| a.estado)
}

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
        assert!(
            p.is_file(),
            "la variable {var_override} apunta a una ruta inexistente: {}",
            p.display()
        );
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
            let estado = cmd
                .status()
                .expect("ejecutar cargo build para binarios auxiliares");
            assert!(
                estado.success(),
                "falló la compilación de binarios auxiliares de aether-proveedores"
            );
        });
    }

    assert!(
        ruta.is_file(),
        "no se encontró el binario auxiliar en {}",
        ruta.display()
    );
    ruta
}

fn bin_claude() -> PathBuf {
    ruta_binario_prueba("claude_prueba", "AETHER_BIN_CLAUDE_PRUEBA")
}

fn bin_acp() -> PathBuf {
    ruta_binario_prueba("acp_prueba", "AETHER_BIN_ACP_PRUEBA")
}

fn ruta_fixture_claude(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("proveedores")
        .join("tests")
        .join("fixtures")
        .join(nombre)
}

fn ruta_fixture_acp(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("proveedores")
        .join("tests")
        .join("fixtures")
        .join("acp")
        .join(nombre)
}

fn config_claude_fixture_ruta(ruta: &Path) -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: bin_claude().into_os_string(),
        ..ConfigClaude::default()
    };
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta.as_os_str().to_os_string(),
    ));
    ConfigAgente::Claude(cfg)
}

fn config_claude_reproducir(fixture: &str) -> ConfigAgente {
    config_claude_fixture_ruta(&ruta_fixture_claude(fixture))
}

fn config_claude_terco(plazo_amable: Duration) -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: bin_claude().into_os_string(),
        plazo_amable: Some(plazo_amable),
        ..ConfigClaude::default()
    };
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("terco"),
    ));
    ConfigAgente::Claude(cfg)
}

fn config_claude_modo(modo: &str, extra: &[(&str, &str)]) -> ConfigAgente {
    let mut cfg = ConfigClaude {
        programa: bin_claude().into_os_string(),
        ..ConfigClaude::default()
    };
    cfg.env
        .push((OsString::from("AETHER_PRUEBA_MODO"), OsString::from(modo)));
    for (clave, valor) in extra {
        cfg.env.push((OsString::from(clave), OsString::from(valor)));
    }
    ConfigAgente::Claude(cfg)
}

fn config_acp_reproducir(agente: AgenteAcp, fixture: &str) -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(agente);
    cfg.programa = bin_acp().into_os_string();
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta_fixture_acp(fixture).into_os_string(),
    ));
    ConfigAgente::Acp(cfg)
}

fn config_acp_modo(agente: AgenteAcp, modo: &str) -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(agente);
    cfg.programa = bin_acp().into_os_string();
    cfg.env
        .push((OsString::from("AETHER_PRUEBA_MODO"), OsString::from(modo)));
    ConfigAgente::Acp(cfg)
}

async fn con_limite<F: Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .expect("tiempo agotado en prueba")
}

fn preparar_almacen_con_proyecto() -> (Arc<Mutex<Almacen>>, ProyectoId) {
    let mut almacen = Almacen::en_memoria().expect("crear almacén en memoria");
    let proyecto = ProyectoId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: proyecto,
                nombre: "Aether".to_owned(),
                ruta: "C:/repo".to_owned(),
            },
            Instante(1),
        )
        .expect("crear proyecto");
    (Arc::new(Mutex::new(almacen)), proyecto)
}

fn crear_hilo_en_almacen(
    almacen: &Arc<Mutex<Almacen>>,
    proyecto: ProyectoId,
    titulo: &str,
    proveedor: &str,
) -> HiloId {
    let hilo = HiloId::nuevo();
    almacen
        .lock()
        .expect("lock almacén")
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: titulo.to_owned(),
                proveedor: proveedor.to_owned(),
            },
            Instante(2),
        )
        .expect("crear hilo");
    hilo
}

// CA-1: Ciclo de turno completo y acumulación de salida (Claude y ACP).

#[tokio::test]
async fn e2e_claude_turno_simple_acumula_texto_y_completa() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();

    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Hilo Claude simple",
        "claude",
        config_claude_reproducir("simple.ndjson"),
    ))
    .await
    .expect("crear e iniciar motor Claude");

    let hilo = motor.hilo_id();
    assert!(motor.turno_activo().is_none());

    let turno = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar mensaje");
    assert_eq!(motor.turno_activo(), Some(turno));

    // Durante el turno el almacén refleja el mensaje del usuario y el turno corriendo.
    {
        let guard = almacen.lock().expect("lock");
        assert_eq!(
            guard.estado().hilo(hilo).map(|h| h.estado),
            Some(EstadoHilo::Ocupado)
        );
        assert_eq!(
            guard
                .turno_activo(hilo)
                .expect("consulta turno")
                .map(|t| t.id),
            Some(turno)
        );
    }

    let mut parciales = String::new();
    let mut vio_fin = false;
    while let Some(ev) = con_limite(motor.siguiente_evento())
        .await
        .expect("bombear evento")
    {
        match ev {
            EventoMotor::Agente(EventoAgente::TextoParcial { texto }) => {
                parciales.push_str(&texto);
            }
            EventoMotor::TurnoFinalizado {
                turno: t,
                estado,
                razon,
                mensaje_error,
            } => {
                assert_eq!(t, turno);
                assert_eq!(estado, EstadoTurno::Completado);
                assert_eq!(razon, RazonFinTurno::Completado);
                assert!(mensaje_error.is_none());
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }

    assert!(vio_fin);
    assert_eq!(parciales, "listo");
    assert!(motor.turno_activo().is_none());
    assert_eq!(
        motor.session_id(),
        Some("00000000-0000-4000-8000-000000000003")
    );

    // El almacén contiene un único mensaje acumulado del asistente (no fragmentado por delta).
    {
        let guard = almacen.lock().expect("lock");
        assert_eq!(
            guard.estado().hilo(hilo).map(|h| h.estado),
            Some(EstadoHilo::Inactivo)
        );
        assert!(
            guard
                .turno_activo(hilo)
                .expect("sin turno activo")
                .is_none()
        );
        assert_eq!(
            estado_turno(&guard, hilo, turno),
            Some(EstadoTurno::Completado)
        );
        let mensajes = guard.mensajes_de_hilo(hilo).expect("mensajes de hilo");
        assert_eq!(mensajes.len(), 2);
        assert_eq!(mensajes[0].rol, Rol::Usuario);
        assert_eq!(mensajes[0].contenido, "responde listo");
        assert_eq!(mensajes[1].rol, Rol::Asistente);
        assert_eq!(mensajes[1].turno, Some(turno));
        assert_eq!(mensajes[1].contenido, "listo");
    }

    let term = con_limite(motor.cerrar()).await.expect("cerrar motor");
    assert!(term.exito());
}

#[tokio::test]
async fn e2e_acp_turno_simple_acumula_texto_y_completa() {
    for (agente, proveedor, fixture, sid_esperado) in [
        (
            AgenteAcp::OpenCode,
            "opencode",
            "opencode-simple.log",
            "ses_000000000000000000000001",
        ),
        (
            AgenteAcp::Antigravity,
            "antigravity",
            "agy-simple.log",
            "00000000-0000-4000-8000-000000000101",
        ),
    ] {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Hilo ACP simple", proveedor);

        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_reproducir(agente, fixture),
        ))
        .await
        .expect("iniciar motor ACP");

        assert_eq!(motor.session_id(), Some(sid_esperado));

        let turno = con_limite(motor.enviar_mensaje("responde solo: listo"))
            .await
            .expect("enviar mensaje ACP");

        let mut vio_lista = false;
        let mut vio_fin = false;
        while let Some(ev) = con_limite(motor.siguiente_evento())
            .await
            .expect("evento ACP")
        {
            match ev {
                EventoMotor::Agente(EventoAgente::SesionLista { session_id, .. }) => {
                    assert_eq!(session_id, sid_esperado);
                    vio_lista = true;
                }
                EventoMotor::TurnoFinalizado {
                    turno: t,
                    estado,
                    razon,
                    ..
                } => {
                    assert_eq!(t, turno);
                    assert_eq!(estado, EstadoTurno::Completado);
                    assert_eq!(razon, RazonFinTurno::Completado);
                    vio_fin = true;
                    break;
                }
                _ => {}
            }
        }

        assert!(vio_lista && vio_fin);
        assert!(motor.turno_activo().is_none());

        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Completado)
            );
            assert_eq!(
                guard.estado().hilo(hilo).map(|h| h.estado),
                Some(EstadoHilo::Inactivo)
            );
            let mensajes = guard.mensajes_de_hilo(hilo).expect("mensajes");
            assert_eq!(mensajes.len(), 2);
            assert_eq!(mensajes[0].rol, Rol::Usuario);
            assert_eq!(mensajes[1].rol, Rol::Asistente);
            assert_eq!(mensajes[1].turno, Some(turno));
            assert_eq!(mensajes[1].contenido, "listo");
        }

        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }
}

// CA-2: Aprobaciones interactivas y mapeo AprobacionId <-> IdAprobacion.

#[tokio::test]
async fn e2e_claude_aprobacion_permitir_y_opcion_no_disponible() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Aprobación allow", "claude");

    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude_reproducir("aprobacion-allow.log"),
    ))
    .await
    .expect("iniciar motor");

    let turno = con_limite(motor.enviar_mensaje("crea allow.txt"))
        .await
        .expect("enviar mensaje");

    let mut aprobacion_vista = None;
    let mut vio_fin = false;

    while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoMotor::AprobacionSolicitada {
                aprobacion,
                turno: t,
                herramienta,
                descripcion,
                opciones,
            } => {
                assert_eq!(t, turno);
                assert_eq!(herramienta, "Write");
                assert_eq!(descripcion, "Write: allow.txt");
                assert!(
                    opciones.permitir_una_vez && !opciones.permitir_siempre && opciones.denegar
                );
                assert_eq!(motor.aprobaciones_pendientes(), 1);
                aprobacion_vista = Some(aprobacion);

                // El almacén refleja el turno esperando aprobación y la aprobación pendiente.
                {
                    let guard = almacen.lock().expect("lock");
                    assert_eq!(
                        estado_turno(&guard, hilo, turno),
                        Some(EstadoTurno::EsperandoAprobacion)
                    );
                    assert_eq!(
                        estado_aprobacion(&guard, turno, aprobacion),
                        Some(EstadoAprobacion::Pendiente)
                    );
                }

                // PermitirSiempre no existe en Claude y debe conservar la aprobación pendiente.
                let err_opcion = motor
                    .resolver_aprobacion(aprobacion, DecisionAgente::PermitirSiempre)
                    .await;
                assert!(matches!(
                    err_opcion,
                    Err(ErrorMotor::Agente(ErrorAgente::OpcionNoDisponible(
                        "permitir_siempre"
                    )))
                ));
                assert_eq!(motor.aprobaciones_pendientes(), 1);
                {
                    let guard = almacen.lock().expect("lock");
                    assert_eq!(
                        estado_aprobacion(&guard, turno, aprobacion),
                        Some(EstadoAprobacion::Pendiente)
                    );
                    assert_eq!(
                        estado_turno(&guard, hilo, turno),
                        Some(EstadoTurno::EsperandoAprobacion)
                    );
                }

                // Ahora sí se aprueba correctamente.
                con_limite(motor.resolver_aprobacion(aprobacion, DecisionAgente::Permitir))
                    .await
                    .expect("aprobar");
                assert_eq!(motor.aprobaciones_pendientes(), 0);
                {
                    let guard = almacen.lock().expect("lock");
                    assert_eq!(
                        estado_aprobacion(&guard, turno, aprobacion),
                        Some(EstadoAprobacion::Aprobada)
                    );
                    assert_eq!(
                        estado_turno(&guard, hilo, turno),
                        Some(EstadoTurno::Corriendo)
                    );
                }

                // Una segunda resolución sobre el mismo AprobacionId es rechazada por decisión.
                let err_doble = motor
                    .resolver_aprobacion(aprobacion, DecisionAgente::Permitir)
                    .await;
                assert!(matches!(
                    err_doble,
                    Err(ErrorMotor::Decision(ErrorDecision::AprobacionYaResuelta(id)))
                        if id == aprobacion
                ));
            }
            EventoMotor::TurnoFinalizado {
                turno: t,
                estado,
                razon,
                ..
            } => {
                assert_eq!(t, turno);
                assert_eq!(estado, EstadoTurno::Completado);
                assert_eq!(razon, RazonFinTurno::Completado);
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }

    assert!(aprobacion_vista.is_some() && vio_fin);

    // El MensajeCompleto tras la aprobación quedó persistido como mensaje del asistente.
    {
        let guard = almacen.lock().expect("lock");
        let mensajes = guard.mensajes_de_hilo(hilo).expect("mensajes");
        assert!(
            mensajes
                .iter()
                .any(|m| m.rol == Rol::Asistente && m.contenido.contains("allow.txt")),
            "se esperaba el mensaje completo del asistente persistido: {mensajes:?}"
        );
    }

    assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_claude_aprobacion_denegar() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Aprobación deny", "claude");

    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude_reproducir("aprobacion-deny.log"),
    ))
    .await
    .expect("iniciar motor");

    let turno = con_limite(motor.enviar_mensaje("crea deny.txt"))
        .await
        .expect("enviar");

    let mut aprobacion_id = None;
    let mut vio_fin = false;

    while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
        match ev {
            EventoMotor::AprobacionSolicitada { aprobacion, .. } => {
                aprobacion_id = Some(aprobacion);
                con_limite(
                    motor
                        .resolver_aprobacion(aprobacion, DecisionAgente::Denegar { mensaje: None }),
                )
                .await
                .expect("denegar");
            }
            EventoMotor::TurnoFinalizado {
                turno: t,
                estado,
                razon,
                ..
            } => {
                assert_eq!(t, turno);
                assert_eq!(estado, EstadoTurno::Completado);
                assert_eq!(razon, RazonFinTurno::Completado);
                vio_fin = true;
                break;
            }
            _ => {}
        }
    }

    let id = aprobacion_id.expect("debió recibirse AprobacionSolicitada");
    assert!(vio_fin);
    {
        let guard = almacen.lock().expect("lock");
        assert_eq!(
            estado_aprobacion(&guard, turno, id),
            Some(EstadoAprobacion::Rechazada)
        );
        assert_eq!(
            estado_turno(&guard, hilo, turno),
            Some(EstadoTurno::Completado)
        );
    }

    assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_acp_aprobacion_permitir_y_denegar() {
    // OpenCode allow -> turno completado, aprobación aprobada.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "OC allow", "opencode");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_reproducir(AgenteAcp::OpenCode, "opencode-allow.log"),
        ))
        .await
        .expect("iniciar oc allow");

        let turno = con_limite(motor.enviar_mensaje("crea allow.txt"))
            .await
            .expect("enviar");

        let mut aprob_id = None;
        let mut vio_fin = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoMotor::AprobacionSolicitada {
                    aprobacion,
                    herramienta,
                    ..
                } => {
                    assert_eq!(herramienta, "write");
                    aprob_id = Some(aprobacion);
                    con_limite(motor.resolver_aprobacion(aprobacion, DecisionAgente::Permitir))
                        .await
                        .expect("permitir");
                }
                EventoMotor::TurnoFinalizado { estado, razon, .. } => {
                    assert_eq!(estado, EstadoTurno::Completado);
                    assert_eq!(razon, RazonFinTurno::Completado);
                    vio_fin = true;
                    break;
                }
                _ => {}
            }
        }
        let id = aprob_id.expect("aprobación OC allow");
        assert!(vio_fin);
        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_aprobacion(&guard, turno, id),
                Some(EstadoAprobacion::Aprobada)
            );
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Completado)
            );
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }

    // OpenCode deny -> agente responde stopReason cancelled -> turno cancelado.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "OC deny", "opencode");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_reproducir(AgenteAcp::OpenCode, "opencode-deny.log"),
        ))
        .await
        .expect("iniciar oc deny");

        let turno = con_limite(motor.enviar_mensaje("crea deny.txt"))
            .await
            .expect("enviar");

        let mut aprob_id = None;
        let mut vio_fin = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoMotor::AprobacionSolicitada { aprobacion, .. } => {
                    aprob_id = Some(aprobacion);
                    con_limite(motor.resolver_aprobacion(
                        aprobacion,
                        DecisionAgente::Denegar { mensaje: None },
                    ))
                    .await
                    .expect("denegar");
                }
                EventoMotor::TurnoFinalizado { estado, razon, .. } => {
                    assert_eq!(estado, EstadoTurno::Cancelado);
                    assert_eq!(razon, RazonFinTurno::Cancelado);
                    vio_fin = true;
                    break;
                }
                _ => {}
            }
        }
        let id = aprob_id.expect("aprobación OC deny");
        assert!(vio_fin);
        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_aprobacion(&guard, turno, id),
                Some(EstadoAprobacion::Rechazada)
            );
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Cancelado)
            );
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }

    // Antigravity allow (id texto) y deny.
    for (fixture, decision, estado_aprob) in [
        (
            "agy-cmdallow.log",
            DecisionAgente::Permitir,
            EstadoAprobacion::Aprobada,
        ),
        (
            "agy-cmddeny.log",
            DecisionAgente::Denegar { mensaje: None },
            EstadoAprobacion::Rechazada,
        ),
    ] {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, fixture, "antigravity");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_reproducir(AgenteAcp::Antigravity, fixture),
        ))
        .await
        .expect("iniciar agy");

        let turno = con_limite(motor.enviar_mensaje("ejecuta comando"))
            .await
            .expect("enviar");

        let mut aprob_id = None;
        let mut vio_fin = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoMotor::AprobacionSolicitada { aprobacion, .. } => {
                    aprob_id = Some(aprobacion);
                    con_limite(motor.resolver_aprobacion(aprobacion, decision.clone()))
                        .await
                        .expect("resolver");
                }
                EventoMotor::TurnoFinalizado { estado, .. } => {
                    assert_eq!(estado, EstadoTurno::Completado);
                    vio_fin = true;
                    break;
                }
                _ => {}
            }
        }
        let id = aprob_id.expect("aprobación agy");
        assert!(vio_fin);
        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(estado_aprobacion(&guard, turno, id), Some(estado_aprob));
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Completado)
            );
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }
}

// CA-3: Interrupción de turno y cancelación forzada coherentes.

#[tokio::test]
async fn e2e_claude_interrupcion_y_cancelacion_forzada() {
    // Interrupción ordenada con cancelar.log.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Interrumpir Claude", "claude");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_reproducir("cancelar.log"),
        ))
        .await
        .expect("iniciar");

        let turno = con_limite(motor.enviar_mensaje("cuenta del 1 al 300"))
            .await
            .expect("enviar");

        let mut interrumpido = false;
        let mut dreno_cancelado = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoMotor::Agente(EventoAgente::SesionLista { .. }) if !interrumpido => {
                    con_limite(motor.interrumpir_turno())
                        .await
                        .expect("interrumpir turno");
                    interrumpido = true;

                    // El almacén refleja de inmediato el turno cancelado y el hilo inactivo.
                    let guard = almacen.lock().expect("lock");
                    assert_eq!(
                        estado_turno(&guard, hilo, turno),
                        Some(EstadoTurno::Cancelado)
                    );
                    assert_eq!(
                        guard.estado().hilo(hilo).map(|h| h.estado),
                        Some(EstadoHilo::Inactivo)
                    );
                }
                EventoMotor::Agente(EventoAgente::FinTurno {
                    razon: RazonFinTurno::Cancelado,
                    ..
                }) => {
                    dreno_cancelado = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(interrumpido && dreno_cancelado);
        assert!(motor.turno_activo().is_none());
        let _ = con_limite(motor.cerrar()).await.expect("cerrar");
    }

    // Cancelación forzada de un subproceso terco con turno activo.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Terco Claude", "claude");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_terco(Duration::from_millis(150)),
        ))
        .await
        .expect("iniciar terco");

        let turno = con_limite(motor.enviar_mensaje("trabaja"))
            .await
            .expect("enviar terco");
        let primero = con_limite(motor.siguiente_evento())
            .await
            .expect("evento terco");
        assert!(matches!(
            primero,
            Some(EventoMotor::Agente(EventoAgente::SesionLista { .. }))
        ));

        let term = con_limite(motor.cancelar()).await.expect("cancelar terco");
        assert!(term.forzada);
        assert!(motor.turno_activo().is_none());

        let guard = almacen.lock().expect("lock");
        assert_eq!(
            estado_turno(&guard, hilo, turno),
            Some(EstadoTurno::Cancelado)
        );
        assert_eq!(
            guard.estado().hilo(hilo).map(|h| h.estado),
            Some(EstadoHilo::Inactivo)
        );
    }
}

#[tokio::test]
async fn e2e_acp_interrupcion_con_aprobaciones_pendientes() {
    // Interrupción estándar en OpenCode y Antigravity.
    for (agente, proveedor, fixture) in [
        (AgenteAcp::OpenCode, "opencode", "opencode-cancel.log"),
        (AgenteAcp::Antigravity, "antigravity", "agy-cancel.log"),
    ] {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, fixture, proveedor);
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_reproducir(agente, fixture),
        ))
        .await
        .expect("iniciar");

        let _ = con_limite(motor.siguiente_evento())
            .await
            .expect("SesionLista");
        let turno = con_limite(motor.enviar_mensaje("escribe un poema largo"))
            .await
            .expect("enviar");

        con_limite(motor.interrumpir_turno())
            .await
            .expect("interrumpir");

        let mut dreno = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            if matches!(
                ev,
                EventoMotor::Agente(EventoAgente::FinTurno {
                    razon: RazonFinTurno::Cancelado,
                    ..
                })
            ) {
                dreno = true;
                break;
            }
        }
        assert!(dreno, "faltó drenar FinTurno::Cancelado en {fixture}");

        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Cancelado)
            );
            assert_eq!(
                guard.estado().hilo(hilo).map(|h| h.estado),
                Some(EstadoHilo::Inactivo)
            );
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }

    // Interrupción con dos aprobaciones pendientes simultáneas en ACP.
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "ACP dos permisos", "antigravity");
    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_acp_modo(AgenteAcp::Antigravity, "cancelar_con_permiso_pendiente"),
    ))
    .await
    .expect("iniciar");

    let _ = con_limite(motor.siguiente_evento())
        .await
        .expect("SesionLista");
    let turno = con_limite(motor.enviar_mensaje("ejecuta acciones"))
        .await
        .expect("enviar");

    let aprobacion_primera = match con_limite(motor.siguiente_evento())
        .await
        .expect("primera solicitud")
        .expect("evento")
    {
        EventoMotor::AprobacionSolicitada { aprobacion, .. } => aprobacion,
        otro => panic!("se esperaba AprobacionSolicitada, llegó {otro:?}"),
    };
    let segunda = con_limite(motor.siguiente_evento())
        .await
        .expect("segunda solicitud")
        .expect("evento");
    assert!(matches!(
        segunda,
        EventoMotor::Agente(EventoAgente::SolicitudAprobacion { .. })
    ));
    assert_eq!(motor.aprobaciones_pendientes(), 2);

    con_limite(motor.interrumpir_turno())
        .await
        .expect("interrumpir con permisos pendientes");
    assert_eq!(motor.aprobaciones_pendientes(), 0);
    assert!(motor.turno_activo().is_none());

    {
        let guard = almacen.lock().expect("lock");
        assert_eq!(
            estado_aprobacion(&guard, turno, aprobacion_primera),
            Some(EstadoAprobacion::Rechazada)
        );
        assert_eq!(
            estado_turno(&guard, hilo, turno),
            Some(EstadoTurno::Cancelado)
        );
        assert_eq!(
            guard.estado().hilo(hilo).map(|h| h.estado),
            Some(EstadoHilo::Inactivo)
        );
    }

    let fin = con_limite(motor.siguiente_evento())
        .await
        .expect("drenar FinTurno")
        .expect("evento fin");
    assert!(matches!(
        fin,
        EventoMotor::Agente(EventoAgente::FinTurno {
            razon: RazonFinTurno::Cancelado,
            ..
        })
    ));
    assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
}

// CA-4: Error de turno, error de protocolo y caída abrupta sin turnos colgados.

#[tokio::test]
async fn e2e_acp_error_de_turno_y_error_de_protocolo_cierran_turno_fallido() {
    // Error JSON-RPC en session/prompt -> FinTurno(Error) -> EstadoTurno::Fallido.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Error turno ACP", "opencode");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_modo(AgenteAcp::OpenCode, "error_turno"),
        ))
        .await
        .expect("iniciar");

        let _ = con_limite(motor.siguiente_evento())
            .await
            .expect("SesionLista");
        let turno = con_limite(motor.enviar_mensaje("falla"))
            .await
            .expect("enviar");

        let ev = con_limite(motor.siguiente_evento())
            .await
            .expect("leer FinTurno de error")
            .expect("evento");
        match ev {
            EventoMotor::TurnoFinalizado {
                turno: t,
                estado,
                razon,
                mensaje_error,
            } => {
                assert_eq!(t, turno);
                assert_eq!(estado, EstadoTurno::Fallido);
                assert_eq!(razon, RazonFinTurno::Error);
                assert!(
                    mensaje_error
                        .as_deref()
                        .is_some_and(|m| m.contains("-32001"))
                );
            }
            otro => panic!("se esperaba TurnoFinalizado(Fallido), llegó {otro:?}"),
        }

        assert!(motor.turno_activo().is_none());
        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Fallido)
            );
            assert_eq!(
                guard.estado().hilo(hilo).map(|h| h.estado),
                Some(EstadoHilo::Inactivo)
            );
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }

    // Error de protocolo en siguiente_evento (`resultado_invalido`) -> Err(ErrorMotor::Agente) + turno Fallido.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Protocolo inválido", "opencode");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_modo(AgenteAcp::OpenCode, "resultado_invalido"),
        ))
        .await
        .expect("iniciar");

        let _ = con_limite(motor.siguiente_evento())
            .await
            .expect("SesionLista");
        let turno = con_limite(motor.enviar_mensaje("invalido"))
            .await
            .expect("enviar");

        let err = con_limite(motor.siguiente_evento()).await;
        assert!(matches!(err, Err(ErrorMotor::Agente(_))));
        assert!(motor.turno_activo().is_none());

        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Fallido)
            );
            assert_eq!(
                guard.estado().hilo(hilo).map(|h| h.estado),
                Some(EstadoHilo::Inactivo)
            );
        }
        let _ = con_limite(motor.cerrar()).await;
    }
}

#[tokio::test]
async fn e2e_caida_abrupta_de_proceso_no_deja_turno_colgado() {
    // Caída en estado Corriendo con texto parcial previo: preserva texto y marca turno Fallido.
    {
        let mut fixture = NamedTempFile::new().expect("crear fixture temporal");
        use std::io::Write;
        writeln!(
            fixture,
            r#"<< {{"type":"user","message":{{"role":"user","content":"hola"}}}}
>> {{"type":"system","subtype":"init","session_id":"00000000-0000-4000-8000-000000000055","cwd":"C:\\repo","model":"claude-haiku-5-5","permissionMode":"default","claude_code_version":"2.1.336","tools":[]}}
>> {{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"antes de caer"}}}}}}
<< {{"type":"salida_inmediata_simulada"}}"#
        )
        .expect("escribir fixture");

        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Caída corriendo", "claude");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_fixture_ruta(fixture.path()),
        ))
        .await
        .expect("iniciar");

        let turno = con_limite(motor.enviar_mensaje("hola"))
            .await
            .expect("enviar");

        let mut vio_aborto = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            if matches!(ev, EventoMotor::TurnoAbortadoPorCaida { turno: t } if t == turno) {
                vio_aborto = true;
            }
        }
        assert!(vio_aborto);
        assert!(motor.turno_activo().is_none());

        {
            let guard = almacen.lock().expect("lock");
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Fallido)
            );
            assert_eq!(
                guard.estado().hilo(hilo).map(|h| h.estado),
                Some(EstadoHilo::Inactivo)
            );
            let mensajes = guard.mensajes_de_hilo(hilo).expect("mensajes");
            assert!(
                mensajes
                    .iter()
                    .any(|m| m.rol == Rol::Asistente && m.contenido == "antes de caer"),
                "el texto acumulado antes de la caída debe conservarse: {mensajes:?}"
            );
        }

        // El hilo queda libre y admite una nueva sesión y un nuevo turno sin bloqueos.
        let mut motor2 = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_reproducir("simple.ndjson"),
        ))
        .await
        .expect("reiniciar en el mismo hilo");
        let turno2 = con_limite(motor2.enviar_mensaje("responde listo"))
            .await
            .expect("segundo turno tras caída");
        while let Some(ev) = con_limite(motor2.siguiente_evento())
            .await
            .expect("evento segundo turno")
        {
            if matches!(ev, EventoMotor::TurnoFinalizado { .. }) {
                break;
            }
        }
        assert_eq!(
            estado_turno(&almacen.lock().expect("lock"), hilo, turno2),
            Some(EstadoTurno::Completado)
        );
        assert!(con_limite(motor2.cerrar()).await.expect("cerrar").exito());
    }

    // Caída en estado EsperandoAprobacion: rechaza la aprobación pendiente y marca turno Fallido.
    {
        let mut fixture = NamedTempFile::new().expect("crear fixture temporal");
        use std::io::Write;
        writeln!(
            fixture,
            r#"<< {{"type":"user","message":{{"role":"user","content":"hola"}}}}
>> {{"type":"control_request","request_id":"req-caida","request":{{"subtype":"can_use_tool","tool_name":"Write","input":{{"file_path":"a.txt"}}}}}}
<< {{"type":"salida_inmediata_simulada"}}"#
        )
        .expect("escribir fixture");

        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Caída aprobando", "claude");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_fixture_ruta(fixture.path()),
        ))
        .await
        .expect("iniciar");

        let turno = con_limite(motor.enviar_mensaje("hola"))
            .await
            .expect("enviar");

        let mut aprob_id = None;
        let mut vio_aborto = false;
        while let Some(ev) = con_limite(motor.siguiente_evento()).await.expect("evento") {
            match ev {
                EventoMotor::AprobacionSolicitada { aprobacion, .. } => {
                    aprob_id = Some(aprobacion);
                }
                EventoMotor::TurnoAbortadoPorCaida { turno: t } if t == turno => {
                    vio_aborto = true;
                }
                _ => {}
            }
        }

        let id = aprob_id.expect("debió registrarse la aprobación");
        assert!(vio_aborto);
        assert_eq!(motor.aprobaciones_pendientes(), 0);

        let guard = almacen.lock().expect("lock");
        assert_eq!(
            estado_aprobacion(&guard, turno, id),
            Some(EstadoAprobacion::Rechazada)
        );
        assert_eq!(
            estado_turno(&guard, hilo, turno),
            Some(EstadoTurno::Fallido)
        );
        assert_eq!(
            guard.estado().hilo(hilo).map(|h| h.estado),
            Some(EstadoHilo::Inactivo)
        );
    }
}

// CA-5: Validación de estado, creación de hilo y errores tipados.

#[tokio::test]
async fn rechaza_comandos_y_estados_invalidos_sin_corromper_almacen() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();

    // Proyecto inexistente en crear_e_iniciar -> ErrorMotor::Decision(ProyectoNoExiste).
    let proyecto_ajeno = ProyectoId::nuevo();
    let err_proy = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto_ajeno,
        "Hilo inválido",
        "claude",
        config_claude_reproducir("simple.ndjson"),
    ))
    .await;
    assert!(matches!(
        err_proy,
        Err(ErrorMotor::Decision(ErrorDecision::ProyectoNoExiste(p))) if p == proyecto_ajeno
    ));

    // Hilo inexistente en iniciar -> ErrorMotor::Decision(HiloNoExiste).
    let hilo_ajeno = HiloId::nuevo();
    let err_hilo = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo_ajeno,
        config_claude_reproducir("simple.ndjson"),
    ))
    .await;
    assert!(matches!(
        err_hilo,
        Err(ErrorMotor::Decision(ErrorDecision::HiloNoExiste(h))) if h == hilo_ajeno
    ));

    // Crear hilo válido con crear_e_iniciar usando proceso terco.
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Hilo validaciones",
        "claude",
        config_claude_terco(Duration::from_millis(150)),
    ))
    .await
    .expect("crear e iniciar");
    let hilo = motor.hilo_id();

    // Interrumpir sin turno activo -> ErrorMotor::EstadoInvalido.
    assert!(matches!(
        motor.interrumpir_turno().await,
        Err(ErrorMotor::EstadoInvalido(_))
    ));

    // Resolver aprobación inexistente -> ErrorMotor::Decision(AprobacionNoExiste).
    let aprob_inexistente = AprobacionId::nuevo();
    assert!(matches!(
        motor
            .resolver_aprobacion(aprob_inexistente, DecisionAgente::Permitir)
            .await,
        Err(ErrorMotor::Decision(ErrorDecision::AprobacionNoExiste(id))) if id == aprob_inexistente
    ));

    // Mensaje vacío -> ErrorMotor::Decision(ContenidoVacio) sin dejar mensaje ni turno.
    assert!(matches!(
        motor.enviar_mensaje("   ").await,
        Err(ErrorMotor::Decision(ErrorDecision::ContenidoVacio { .. }))
    ));
    {
        let guard = almacen.lock().expect("lock");
        assert!(guard.mensajes_de_hilo(hilo).expect("mensajes").is_empty());
        assert!(guard.turno_activo(hilo).expect("turno").is_none());
    }

    // Iniciar turno real y verificar que un segundo enviar_mensaje se rechaza sin agregar mensaje huérfano.
    let turno = con_limite(motor.enviar_mensaje("primer turno"))
        .await
        .expect("iniciar primer turno");
    assert!(matches!(
        motor.enviar_mensaje("segundo simultáneo").await,
        Err(ErrorMotor::Decision(ErrorDecision::TurnoActivoEnHilo(h))) if h == hilo
    ));
    {
        let guard = almacen.lock().expect("lock");
        let mensajes = guard.mensajes_de_hilo(hilo).expect("mensajes");
        assert_eq!(mensajes.len(), 1);
        assert_eq!(mensajes[0].contenido, "primer turno");
        assert_eq!(
            guard.turno_activo(hilo).expect("turno").map(|t| t.id),
            Some(turno)
        );
    }

    let _ = con_limite(motor.cancelar()).await.expect("cancelar");
}

// CA-6: Concurrencia de Arc<Mutex<Almacen>> sin retener el lock en .await.

#[tokio::test]
async fn almacen_accesible_concurrentemente_durante_espera_de_sesion() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let suscripcion = almacen.lock().expect("lock").suscribir();

    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Concurrencia almacén",
        "claude",
        config_claude_terco(Duration::from_millis(150)),
    ))
    .await
    .expect("crear e iniciar terco");
    let hilo = motor.hilo_id();

    let turno = con_limite(motor.enviar_mensaje("espera bloqueada"))
        .await
        .expect("enviar");

    // Consumir SesionLista; la siguiente lectura quedará suspendida esperando stdout.
    let primero = con_limite(motor.siguiente_evento())
        .await
        .expect("SesionLista");
    assert!(matches!(
        primero,
        Some(EventoMotor::Agente(EventoAgente::SesionLista { .. }))
    ));

    // Mientras `siguiente_evento()` está en espera asíncrona, el Mutex del almacén debe estar libre.
    {
        let fut = motor.siguiente_evento();
        tokio::pin!(fut);

        tokio::select! {
            res = &mut fut => {
                panic!("el proceso terco no debía emitir más eventos, devolvió {res:?}");
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                let guard = almacen
                    .try_lock()
                    .expect("el lock del almacén NO debe retenerse durante un .await");
                assert_eq!(
                    guard.turno_activo(hilo).expect("turno activo").map(|t| t.id),
                    Some(turno)
                );
            }
        }
    }

    // Verificar que la suscripción del almacén recibió los eventos confirmados en orden.
    let mut eventos = Vec::new();
    while let Ok(ev) = suscripcion.try_recv() {
        eventos.push(ev.evento);
    }
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, Evento::HiloCreado { .. }))
    );
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, Evento::MensajeAgregado { .. }))
    );
    assert!(
        eventos
            .iter()
            .any(|e| matches!(e, Evento::TurnoIniciado { .. }))
    );

    let _ = con_limite(motor.cancelar()).await.expect("cancelar terco");
}

// Un fallo del almacén al cerrar no debe perder el turno activo del motor.
#[tokio::test]
async fn fallo_del_almacen_al_cerrar_conserva_el_turno_activo() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Fallo de cierre",
        "claude",
        config_claude_terco(Duration::from_millis(150)),
    ))
    .await
    .expect("crear e iniciar");
    let turno = con_limite(motor.enviar_mensaje("trabaja"))
        .await
        .expect("enviar");

    // Envenena el mutex para que el cierre en el almacén falle.
    let envenenador = Arc::clone(&almacen);
    let _ = std::thread::spawn(move || {
        let _guard = envenenador.lock().expect("lock");
        panic!("envenenar el almacén");
    })
    .join();

    let res = con_limite(motor.cancelar()).await;
    assert!(matches!(res, Err(ErrorMotor::EstadoInvalido(_))));
    assert_eq!(motor.turno_activo(), Some(turno));
}

// Cierre por inactividad en el límite de turno y reanudación nativa.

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

fn contar_mensajes_y_turnos(almacen: &Arc<Mutex<Almacen>>, hilo: HiloId) -> (usize, usize) {
    let guard = almacen.lock().expect("lock");
    (
        guard.mensajes_de_hilo(hilo).expect("mensajes").len(),
        guard.turnos_de_hilo(hilo).expect("turnos").len(),
    )
}

#[test]
fn plazos_de_inactividad_exportados() {
    assert_eq!(PLAZO_INACTIVIDAD_MINIMO, Duration::from_secs(10 * 60));
    assert_eq!(PLAZO_INACTIVIDAD_DEFECTO, Duration::from_secs(15 * 60));
}

#[tokio::test]
async fn inactividad_rechaza_plazo_menor_al_minimo() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let t0 = Instant::now();
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Plazo corto",
        "claude",
        config_claude_reproducir("simple.ndjson"),
    ))
    .await
    .expect("crear motor");
    assert!(motor.ultima_actividad() >= t0);
    assert!(motor.sesion_activa());

    let r = con_limite(motor.cerrar_si_inactivo_en(
        t0 + Duration::from_secs(3600),
        Duration::from_secs(9 * 60 + 59),
    ))
    .await;
    assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
    assert!(motor.sesion_activa());

    let r = con_limite(motor.cerrar_si_inactivo(Some(Duration::from_secs(60)))).await;
    assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
    assert!(motor.sesion_activa());

    let _ = con_limite(motor.cancelar()).await;
}

#[tokio::test]
async fn inactividad_nunca_cierra_en_mitad_de_turno_ni_con_aprobacion_pendiente() {
    // Turno activo.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Turno activo", "claude");
        let t0 = Instant::now();
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_terco(Duration::from_millis(300)),
        ))
        .await
        .expect("iniciar");
        con_limite(motor.enviar_mensaje("hola"))
            .await
            .expect("enviar");
        loop {
            let ev = con_limite(motor.siguiente_evento())
                .await
                .expect("evento")
                .expect("debe llegar SesionLista");
            if matches!(ev, EventoMotor::Agente(EventoAgente::SesionLista { .. })) {
                break;
            }
        }
        let r = con_limite(
            motor.cerrar_si_inactivo_en(t0 + Duration::from_secs(3600), PLAZO_INACTIVIDAD_DEFECTO),
        )
        .await;
        assert!(matches!(r, Ok(None)), "{r:?}");
        assert!(motor.sesion_activa());
        assert!(motor.turno_activo().is_some());
        let _ = con_limite(motor.cancelar()).await.expect("cancelar");
    }

    // Aprobación pendiente.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Aprobación pendiente", "claude");
        let t0 = Instant::now();
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_claude_reproducir("aprobacion-allow.log"),
        ))
        .await
        .expect("iniciar");
        con_limite(motor.enviar_mensaje("crea allow.txt"))
            .await
            .expect("enviar");
        loop {
            let ev = con_limite(motor.siguiente_evento())
                .await
                .expect("evento")
                .expect("debe llegar la aprobación");
            if matches!(ev, EventoMotor::AprobacionSolicitada { .. }) {
                break;
            }
        }
        let r = con_limite(
            motor.cerrar_si_inactivo_en(t0 + Duration::from_secs(3600), PLAZO_INACTIVIDAD_DEFECTO),
        )
        .await;
        assert!(matches!(r, Ok(None)), "{r:?}");
        assert!(motor.sesion_activa());
        assert_eq!(motor.aprobaciones_pendientes(), 1);
        let _ = con_limite(motor.cancelar()).await.expect("cancelar");
    }
}

#[tokio::test]
async fn inactividad_no_cierra_antes_del_plazo_y_actualiza_ultima_actividad() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Inactividad",
        "claude",
        config_claude_reproducir("simple.ndjson"),
    ))
    .await
    .expect("crear motor");
    let inicial = motor.ultima_actividad();

    let turno = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar");
    assert_eq!(
        completar_turno(&mut motor, turno).await,
        EstadoTurno::Completado
    );
    let ultima = motor.ultima_actividad();
    assert!(ultima >= inicial);
    #[cfg(windows)]
    assert!(motor.memoria().is_some());

    let r = con_limite(motor.cerrar_si_inactivo_en(
        ultima + Duration::from_secs(14 * 60),
        PLAZO_INACTIVIDAD_DEFECTO,
    ))
    .await;
    assert!(matches!(r, Ok(None)), "{r:?}");
    assert!(motor.sesion_activa());

    let r = con_limite(motor.cerrar_si_inactivo_en(
        ultima + PLAZO_INACTIVIDAD_DEFECTO,
        PLAZO_INACTIVIDAD_DEFECTO,
    ))
    .await;
    assert!(matches!(r, Ok(Some(_))), "{r:?}");
    assert!(!motor.sesion_activa());
    assert!(motor.memoria().is_none());

    let r = con_limite(motor.cerrar_si_inactivo_en(
        ultima + PLAZO_INACTIVIDAD_DEFECTO,
        PLAZO_INACTIVIDAD_DEFECTO,
    ))
    .await;
    assert!(matches!(r, Ok(None)), "{r:?}");
    assert!(!motor.sesion_activa());

    let r = con_limite(motor.cerrar()).await;
    assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
    let r = con_limite(motor.cancelar()).await;
    assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
}

#[tokio::test]
async fn e2e_claude_cierra_por_inactividad_y_reanuda_con_resume() {
    let dir = tempfile::tempdir().expect("directorio temporal");
    let registro = dir.path().join("args.ndjson");
    let mut cfg = ConfigClaude {
        programa: bin_claude().into_os_string(),
        ..ConfigClaude::default()
    };
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta_fixture_claude("simple.ndjson").into_os_string(),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_REGISTRO_ARGS"),
        registro.clone().into_os_string(),
    ));

    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Reanudar",
        "claude",
        ConfigAgente::Claude(cfg),
    ))
    .await
    .expect("crear motor");
    let hilo = motor.hilo_id();
    let sid = "00000000-0000-4000-8000-000000000003";

    let turno1 = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar turno 1");
    assert_eq!(
        completar_turno(&mut motor, turno1).await,
        EstadoTurno::Completado
    );
    assert_eq!(motor.session_id(), Some(sid));

    let r = con_limite(motor.cerrar_si_inactivo_en(
        motor.ultima_actividad() + PLAZO_INACTIVIDAD_DEFECTO,
        PLAZO_INACTIVIDAD_DEFECTO,
    ))
    .await;
    assert!(matches!(r, Ok(Some(_))), "{r:?}");
    assert!(!motor.sesion_activa());
    assert_eq!(motor.session_id(), Some(sid));
    assert!(matches!(
        con_limite(motor.siguiente_evento()).await,
        Ok(None)
    ));

    let r = con_limite(motor.enviar_mensaje("   ")).await;
    assert!(
        matches!(
            r,
            Err(ErrorMotor::Decision(ErrorDecision::ContenidoVacio { .. }))
        ),
        "{r:?}"
    );
    assert!(!motor.sesion_activa());
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (2, 1));

    let antes = motor.ultima_actividad();
    let turno2 = con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar turno 2");
    assert!(motor.sesion_activa());
    assert!(motor.ultima_actividad() >= antes);
    assert_eq!(
        completar_turno(&mut motor, turno2).await,
        EstadoTurno::Completado
    );
    assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (4, 2));
    assert_eq!(motor.session_id(), Some(sid));
    let _ = con_limite(motor.cerrar()).await.expect("cerrar");

    let texto = std::fs::read_to_string(&registro).expect("leer registro de argumentos");
    let invocaciones: Vec<Vec<String>> = texto
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("línea JSON");
            serde_json::from_value(v["args"].clone()).expect("lista de argumentos")
        })
        .collect();
    assert_eq!(invocaciones.len(), 2, "{invocaciones:?}");
    assert!(!invocaciones[0].iter().any(|a| a == "--resume"));
    assert!(
        invocaciones[1]
            .windows(2)
            .any(|w| w[0] == "--resume" && w[1] == sid),
        "{:?}",
        invocaciones[1]
    );
}

#[tokio::test]
async fn e2e_acp_y_desde_sesion_cierran_por_inactividad_sin_reanudacion_nativa() {
    // ACP sin reanudación nativa.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "ACP inactivo", "opencode");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_reproducir(AgenteAcp::OpenCode, "opencode-simple.log"),
        ))
        .await
        .expect("iniciar");
        let turno = con_limite(motor.enviar_mensaje("responde solo: listo"))
            .await
            .expect("enviar");
        assert_eq!(
            completar_turno(&mut motor, turno).await,
            EstadoTurno::Completado
        );
        let r = con_limite(motor.cerrar_si_inactivo_en(
            motor.ultima_actividad() + PLAZO_INACTIVIDAD_DEFECTO,
            PLAZO_INACTIVIDAD_DEFECTO,
        ))
        .await;
        assert!(matches!(r, Ok(Some(_))), "{r:?}");
        assert!(!motor.sesion_activa());
        let antes = contar_mensajes_y_turnos(&almacen, hilo);

        let r = con_limite(motor.enviar_mensaje("hola")).await;
        assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
        assert!(!motor.sesion_activa());
        assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), antes);
    }

    // Sesión vinculada sin configuración base.
    {
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Desde sesión", "claude");
        let sesion = con_limite(SesionAgente::iniciar(config_claude_reproducir(
            "simple.ndjson",
        )))
        .await
        .expect("iniciar sesión");
        let mut motor =
            MotorHilo::desde_sesion(Arc::clone(&almacen), hilo, sesion).expect("vincular");
        let r = con_limite(motor.cerrar_si_inactivo_en(
            motor.ultima_actividad() + PLAZO_INACTIVIDAD_DEFECTO,
            PLAZO_INACTIVIDAD_DEFECTO,
        ))
        .await;
        assert!(matches!(r, Ok(Some(_))), "{r:?}");
        assert!(!motor.sesion_activa());

        let r = con_limite(motor.enviar_mensaje("hola")).await;
        assert!(matches!(r, Err(ErrorMotor::EstadoInvalido(_))), "{r:?}");
        assert!(!motor.sesion_activa());
        assert_eq!(contar_mensajes_y_turnos(&almacen, hilo), (0, 0));
    }
}

// Solicitudes rechazadas automáticamente, topes de espera y de texto.

/// Lee eventos hasta `TurnoFinalizado`; devuelve las rechazadas vistas.
async fn leer_hasta_fin_sin_aprobaciones(motor: &mut MotorHilo, turno: TurnoId) -> usize {
    let mut rechazadas = 0;
    loop {
        let ev = con_limite(motor.siguiente_evento())
            .await
            .expect("evento")
            .expect("el turno debe cerrarse");
        match ev {
            EventoMotor::AprobacionSolicitada { .. }
            | EventoMotor::Agente(EventoAgente::SolicitudAprobacion { .. }) => {
                panic!("una solicitud rechazada no debe quedar pendiente: {ev:?}")
            }
            EventoMotor::Agente(EventoAgente::AprobacionRechazada { .. }) => {
                rechazadas += 1;
                assert_eq!(motor.aprobaciones_pendientes(), 0);
            }
            EventoMotor::TurnoFinalizado {
                turno: t, estado, ..
            } => {
                assert_eq!(t, turno);
                assert_eq!(estado, EstadoTurno::Completado);
                return rechazadas;
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn solicitudes_rechazadas_automaticamente_no_se_registran() {
    // Claude: entrada enorme denegada por la sesión.
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Entrada enorme", "claude");
    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude_modo("aprobacion_enorme", &[]),
    ))
    .await
    .expect("iniciar motor");
    let turno = con_limite(motor.enviar_mensaje("inicia"))
        .await
        .expect("enviar");
    assert_eq!(leer_hasta_fin_sin_aprobaciones(&mut motor, turno).await, 1);
    {
        let guard = almacen.lock().expect("lock");
        assert!(
            guard
                .aprobaciones_de_turno(turno)
                .expect("aprobaciones")
                .is_empty()
        );
    }
    let _ = con_limite(motor.cancelar()).await;

    // ACP: permiso fuera de turno y permiso de otra sesión.
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Permisos inválidos", "acp");
    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_acp_modo(AgenteAcp::Antigravity, "permiso_invalido"),
    ))
    .await
    .expect("iniciar motor acp");
    loop {
        let ev = con_limite(motor.siguiente_evento())
            .await
            .expect("evento")
            .expect("evento fuera de turno");
        if matches!(
            ev,
            EventoMotor::Agente(EventoAgente::AprobacionRechazada { .. })
        ) {
            break;
        }
    }
    let turno = con_limite(motor.enviar_mensaje("hola"))
        .await
        .expect("enviar");
    assert_eq!(leer_hasta_fin_sin_aprobaciones(&mut motor, turno).await, 1);
    {
        let guard = almacen.lock().expect("lock");
        assert!(
            guard
                .aprobaciones_de_turno(turno)
                .expect("aprobaciones")
                .is_empty()
        );
    }
    let _ = con_limite(motor.cerrar()).await;
}

#[tokio::test]
async fn aprobaciones_que_exceden_la_espera_se_deniegan() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Tormenta", "claude");
    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude_modo(
            "tormenta_aprobaciones",
            &[
                ("AETHER_PRUEBA_CANTIDAD", "4"),
                ("AETHER_PRUEBA_ESPERA_DENY", "req-tormenta-3"),
            ],
        ),
    ))
    .await
    .expect("iniciar motor")
    .con_max_aprobaciones_en_espera(2);
    let turno = con_limite(motor.enviar_mensaje("inicia"))
        .await
        .expect("enviar");

    let ev = con_limite(motor.siguiente_evento()).await.expect("evento");
    assert!(
        matches!(ev, Some(EventoMotor::AprobacionSolicitada { .. })),
        "{ev:?}"
    );
    for _ in 0..2 {
        let ev = con_limite(motor.siguiente_evento()).await.expect("evento");
        assert!(
            matches!(
                ev,
                Some(EventoMotor::Agente(
                    EventoAgente::SolicitudAprobacion { .. }
                ))
            ),
            "{ev:?}"
        );
    }
    let ev = con_limite(motor.siguiente_evento()).await.expect("evento");
    match ev {
        Some(EventoMotor::Agente(EventoAgente::AprobacionRechazada { motivo, .. })) => {
            assert!(motivo.contains("en espera"), "{motivo}");
        }
        otro => panic!("se esperaba AprobacionRechazada, llegó {otro:?}"),
    }
    assert_eq!(motor.aprobaciones_pendientes(), 3);

    // El agente solo cierra el turno si recibió la denegación de `req-tormenta-3`.
    loop {
        let ev = con_limite(motor.siguiente_evento())
            .await
            .expect("evento")
            .expect("el turno debe cerrarse");
        if let EventoMotor::TurnoFinalizado { turno: t, .. } = ev {
            assert_eq!(t, turno);
            break;
        }
    }
    let _ = con_limite(motor.cancelar()).await;
}

#[tokio::test]
async fn texto_parcial_que_excede_el_maximo_se_vuelca_al_almacen() {
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Texto enorme", "claude");
    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_claude_modo("texto_parcial_enorme", &[("AETHER_PRUEBA_CANTIDAD", "9")]),
    ))
    .await
    .expect("iniciar motor");
    let turno = con_limite(motor.enviar_mensaje("inicia"))
        .await
        .expect("enviar");

    let textos_asistente = |almacen: &Arc<Mutex<Almacen>>| -> Vec<usize> {
        almacen
            .lock()
            .expect("lock")
            .mensajes_de_hilo(hilo)
            .expect("mensajes")
            .into_iter()
            .filter(|m| m.rol == Rol::Asistente)
            .map(|m| m.contenido.len())
            .collect()
    };
    let mut parciales = 0;
    while parciales < 9 {
        let ev = con_limite(motor.siguiente_evento())
            .await
            .expect("evento")
            .expect("evento de texto");
        if matches!(ev, EventoMotor::Agente(EventoAgente::TextoParcial { .. })) {
            parciales += 1;
        }
    }
    // Superado el máximo, lo acumulado ya está persistido aunque el turno siga.
    assert_eq!(motor.turno_activo(), Some(turno));
    assert_eq!(textos_asistente(&almacen), vec![9 * 1024 * 1024]);

    loop {
        let ev = con_limite(motor.siguiente_evento())
            .await
            .expect("evento")
            .expect("el turno debe cerrarse");
        if let EventoMotor::TurnoFinalizado { estado, .. } = ev {
            assert_eq!(estado, EstadoTurno::Completado);
            break;
        }
    }
    assert_eq!(textos_asistente(&almacen), vec![9 * 1024 * 1024]);
    let _ = con_limite(motor.cerrar()).await;
}

// ---------- cuotas por proveedor ----------

const SESION_CLAUDE: &str = "00000000-0000-4000-8000-000000000003";
const SESION_ACP: &str = "ses_000000000000000000000001";

/// Escribe una fixture sintética temporal y devuelve su manejador.
fn fixture_temporal(lineas: &[String]) -> NamedTempFile {
    use std::io::Write as _;
    let mut archivo = NamedTempFile::new().expect("fixture temporal");
    for linea in lineas {
        writeln!(archivo, "{linea}").expect("escribir fixture");
    }
    archivo.flush().expect("vaciar fixture");
    archivo
}

fn limite_claude(utilizacion: f64) -> String {
    serde_json::json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed_warning",
            "resetsAt": 1_796_400_000_i64,
            "rateLimitType": "seven_day",
            "utilization": utilizacion,
            "isUsingOverage": false
        },
        "session_id": SESION_CLAUDE
    })
    .to_string()
}

fn fixture_claude_cuota() -> NamedTempFile {
    fixture_temporal(&[
        serde_json::json!({
            "type": "system",
            "subtype": "init",
            "cwd": "C:/repo",
            "session_id": SESION_CLAUDE,
            "model": "claude-haiku-5-5"
        })
        .to_string(),
        limite_claude(0.88),
        limite_claude(0.91),
        serde_json::json!({
            "type": "assistant",
            "message": {
                "id": "msg_000000000000000000000001",
                "role": "assistant",
                "content": [{"type": "text", "text": "listo"}]
            },
            "session_id": SESION_CLAUDE
        })
        .to_string(),
        serde_json::json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "listo",
            "total_cost_usd": 0.0125,
            "session_id": SESION_CLAUDE
        })
        .to_string(),
    ])
}

/// Handshake ACP tomado de la captura saneada de OpenCode, seguido de `resto`.
fn fixture_acp_cuota(resto: &[serde_json::Value]) -> NamedTempFile {
    let base =
        std::fs::read_to_string(ruta_fixture_acp("opencode-simple.log")).expect("leer captura ACP");
    let mut lineas: Vec<String> = base
        .lines()
        .take_while(|l| !l.contains("\"session/prompt\""))
        .map(str::to_owned)
        .collect();
    lineas.push(format!(
        "<< {}",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {"sessionId": SESION_ACP, "prompt": [{"type": "text", "text": "hola"}]}
        })
    ));
    lineas.extend(resto.iter().map(|v| format!(">> {v}")));
    fixture_temporal(&lineas)
}

fn config_acp_fixture_ruta(agente: AgenteAcp, ruta: &Path) -> ConfigAgente {
    let mut cfg = ConfigAcp::con_agente(agente);
    cfg.programa = bin_acp().into_os_string();
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_MODO"),
        OsString::from("reproducir"),
    ));
    cfg.env.push((
        OsString::from("AETHER_PRUEBA_FIXTURE"),
        ruta.as_os_str().to_os_string(),
    ));
    ConfigAgente::Acp(cfg)
}

/// Bombea eventos hasta `TurnoFinalizado` y devuelve todos los recibidos.
async fn bombear_hasta_fin(motor: &mut MotorHilo) -> Vec<EventoMotor> {
    let mut eventos = Vec::new();
    while let Some(ev) = con_limite(motor.siguiente_evento())
        .await
        .expect("bombear evento")
    {
        let fin = matches!(ev, EventoMotor::TurnoFinalizado { .. });
        eventos.push(ev);
        if fin {
            break;
        }
    }
    eventos
}

fn avisos_cuota(eventos: &[EventoMotor]) -> Vec<(&EstadoCuota, u8)> {
    eventos
        .iter()
        .filter_map(|e| match e {
            EventoMotor::AvisoCuota { cuota, umbral_pct } => Some((cuota, *umbral_pct)),
            _ => None,
        })
        .collect()
}

fn cuotas_actualizadas(eventos: &[EventoMotor]) -> Vec<&EstadoCuota> {
    eventos
        .iter()
        .filter_map(|e| match e {
            EventoMotor::CuotaActualizada { cuota } => Some(cuota),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn e2e_claude_persiste_cuota_y_emite_aviso_unico_al_cruzar_80() {
    let fixture = fixture_claude_cuota();
    let (almacen, proyecto) = preparar_almacen_con_proyecto();
    let mut motor = con_limite(MotorHilo::crear_e_iniciar(
        Arc::clone(&almacen),
        proyecto,
        "Hilo con cuota",
        "Claude",
        config_claude_fixture_ruta(fixture.path()),
    ))
    .await
    .expect("crear e iniciar motor Claude");

    con_limite(motor.enviar_mensaje("responde listo"))
        .await
        .expect("enviar mensaje");
    let eventos = bombear_hasta_fin(&mut motor).await;

    let actualizadas = cuotas_actualizadas(&eventos);
    assert_eq!(actualizadas.len(), 3, "{eventos:?}");
    assert_eq!(actualizadas[0].usado_pct, Some(88));
    assert_eq!(actualizadas[1].usado_pct, Some(91));
    assert_eq!(actualizadas[2].usado_pct, Some(91));
    assert_eq!(actualizadas[2].costo_usd, Some(0.0125));

    let avisos = avisos_cuota(&eventos);
    assert_eq!(avisos.len(), 1, "{eventos:?}");
    assert_eq!(avisos[0].1, 80);
    assert_eq!(avisos[0].0.usado_pct, Some(88));
    // El aviso llega justo después de la lectura que lo provocó.
    let pos_aviso = eventos
        .iter()
        .position(|e| matches!(e, EventoMotor::AvisoCuota { .. }))
        .unwrap();
    assert!(matches!(
        &eventos[pos_aviso - 1],
        EventoMotor::CuotaActualizada { cuota } if cuota.usado_pct == Some(88)
    ));
    assert!(matches!(
        eventos.last(),
        Some(EventoMotor::TurnoFinalizado {
            estado: EstadoTurno::Completado,
            ..
        })
    ));

    {
        let guard = almacen.lock().expect("lock");
        let cuota = guard
            .cuota("claude")
            .expect("leer cuota")
            .expect("cuota persistida");
        assert_eq!(cuota.proveedor, "claude");
        assert_eq!(cuota.usado_pct, Some(91));
        assert_eq!(cuota.ventana.as_deref(), Some("seven_day"));
        assert_eq!(cuota.reinicio, Some(Instante(1_796_400_000_000)));
        assert_eq!(cuota.costo_usd, Some(0.0125));
        assert!(!cuota.agotada);
        let avisos_log = guard
            .eventos_desde(0)
            .expect("log")
            .into_iter()
            .filter(|c| matches!(c.evento, Evento::AvisoCuota { .. }))
            .count();
        assert_eq!(avisos_log, 1);
    }
    assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
}

#[tokio::test]
async fn e2e_acp_persiste_cuota_desde_usage_update_y_error_agotada() {
    // usage_update al 84 % de Antigravity: aviso y persistencia.
    {
        let fixture = fixture_acp_cuota(&[
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": SESION_ACP,
                    "update": {
                        "sessionUpdate": "usage_update",
                        "used": 840_000,
                        "size": 1_000_000,
                        "cost": {"amount": 0.3, "currency": "USD"}
                    }
                }
            }),
            serde_json::json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}}),
        ]);
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Cuota ACP", "antigravity");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_fixture_ruta(AgenteAcp::Antigravity, fixture.path()),
        ))
        .await
        .expect("iniciar");
        con_limite(motor.enviar_mensaje("hola"))
            .await
            .expect("enviar");
        let eventos = bombear_hasta_fin(&mut motor).await;
        let actualizadas = cuotas_actualizadas(&eventos);
        assert_eq!(actualizadas.len(), 1, "{eventos:?}");
        assert_eq!(avisos_cuota(&eventos).len(), 1);
        {
            let guard = almacen.lock().expect("lock");
            let cuota = guard.cuota("antigravity").unwrap().expect("cuota");
            assert_eq!(cuota.usado_pct, Some(84));
            assert_eq!(cuota.ventana.as_deref(), Some("contexto"));
            assert_eq!(cuota.costo_usd, Some(0.3));
            assert!(!cuota.agotada);
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }

    // Error de turno RESOURCE_EXHAUSTED con reintento relativo en OpenCode.
    {
        let fixture = fixture_acp_cuota(&[serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "error": {
                "code": -32603,
                "message": "Resource exhausted",
                "data": {"code": "RESOURCE_EXHAUSTED", "retryAfter": 120}
            }
        })]);
        let (almacen, proyecto) = preparar_almacen_con_proyecto();
        let hilo = crear_hilo_en_almacen(&almacen, proyecto, "Cuota agotada", "opencode");
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_fixture_ruta(AgenteAcp::OpenCode, fixture.path()),
        ))
        .await
        .expect("iniciar");
        let turno = con_limite(motor.enviar_mensaje("hola"))
            .await
            .expect("enviar");
        let antes = Instante::ahora();
        let eventos = bombear_hasta_fin(&mut motor).await;
        let avisos = avisos_cuota(&eventos);
        assert_eq!(avisos.len(), 1, "{eventos:?}");
        assert!(avisos[0].0.agotada);
        assert!(matches!(
            eventos.last(),
            Some(EventoMotor::TurnoFinalizado {
                estado: EstadoTurno::Fallido,
                ..
            })
        ));
        {
            let guard = almacen.lock().expect("lock");
            let cuota = guard.cuota("opencode").unwrap().expect("cuota");
            assert!(cuota.agotada);
            let reinicio = cuota.reinicio.expect("reinicio");
            assert!(reinicio > cuota.actualizado);
            assert!(reinicio.0 >= antes.0 + 120_000 - 5_000);
            assert!(reinicio.0 - cuota.actualizado.0 == 120_000);
            assert_eq!(
                estado_turno(&guard, hilo, turno),
                Some(EstadoTurno::Fallido)
            );
        }
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }
}

#[tokio::test]
async fn e2e_cuota_persiste_entre_sesiones_y_se_recupera_tras_reinicio() {
    let bd = NamedTempFile::new().expect("bd temporal");
    let ruta = bd.path().to_path_buf();
    let proyecto = ProyectoId::nuevo();
    let hilo;
    {
        let mut almacen = Almacen::abrir(&ruta).expect("abrir almacén");
        almacen
            .ejecutar(
                Comando::CrearProyecto {
                    id: proyecto,
                    nombre: "Aether".to_owned(),
                    ruta: "C:/repo".to_owned(),
                },
                Instante(1),
            )
            .expect("crear proyecto");
        let almacen = Arc::new(Mutex::new(almacen));
        hilo = crear_hilo_en_almacen(&almacen, proyecto, "Sesión 1", "opencode");
        let fixture = fixture_acp_cuota(&[serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "error": {"code": 429, "message": "quota exceeded, resets at 2026-12-05T18:00:00Z"}
        })]);
        let mut motor = con_limite(MotorHilo::iniciar(
            Arc::clone(&almacen),
            hilo,
            config_acp_fixture_ruta(AgenteAcp::OpenCode, fixture.path()),
        ))
        .await
        .expect("iniciar");
        con_limite(motor.enviar_mensaje("hola"))
            .await
            .expect("enviar");
        let eventos = bombear_hasta_fin(&mut motor).await;
        assert_eq!(avisos_cuota(&eventos).len(), 1);
        assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
    }

    let almacen = Arc::new(Mutex::new(Almacen::abrir(&ruta).expect("reabrir")));
    {
        let guard = almacen.lock().expect("lock");
        let cuota = guard.estado().cuota("opencode").cloned().expect("cuota");
        assert!(cuota.agotada);
        assert_eq!(cuota.reinicio, Some(Instante(1_796_493_600_000)));
        assert_eq!(guard.cuota("opencode").unwrap(), Some(cuota));
    }

    // Tras el reinicio de la ventana, una lectura al 15 % limpia el agotamiento sin aviso
    // y una posterior al 81 % vuelve a avisar.
    let fixture = fixture_acp_cuota(&[
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": SESION_ACP, "update": {"sessionUpdate": "usage_update", "used": 150, "size": 1_000}}
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": SESION_ACP, "update": {"sessionUpdate": "usage_update", "used": 810, "size": 1_000}}
        }),
        serde_json::json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}}),
    ]);
    let mut motor = con_limite(MotorHilo::iniciar(
        Arc::clone(&almacen),
        hilo,
        config_acp_fixture_ruta(AgenteAcp::OpenCode, fixture.path()),
    ))
    .await
    .expect("iniciar segunda sesión");
    con_limite(motor.enviar_mensaje("hola"))
        .await
        .expect("enviar");
    let eventos = bombear_hasta_fin(&mut motor).await;
    let actualizadas = cuotas_actualizadas(&eventos);
    assert_eq!(actualizadas.len(), 2, "{eventos:?}");
    assert_eq!(actualizadas[0].usado_pct, Some(15));
    assert!(!actualizadas[0].agotada);
    assert_eq!(actualizadas[0].reinicio, None);
    let avisos = avisos_cuota(&eventos);
    assert_eq!(avisos.len(), 1);
    assert_eq!(avisos[0].0.usado_pct, Some(81));
    {
        let guard = almacen.lock().expect("lock");
        let cuota = guard.cuota("opencode").unwrap().expect("cuota");
        assert_eq!(cuota.usado_pct, Some(81));
        assert!(!cuota.agotada);
    }
    assert!(con_limite(motor.cerrar()).await.expect("cerrar").exito());
}

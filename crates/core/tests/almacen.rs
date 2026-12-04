//! Tests del almacen SQLite y la suscripcion.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{SystemTime, UNIX_EPOCH};

use aether_core::almacen::{Almacen, ErrorAlmacen};
use aether_core::dominio::{
    Aprobacion, EstadoAprobacion, EstadoHilo, EstadoTurno, Hilo, Instante, Mensaje, Rol,
};
use aether_core::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision, Estado, Evento};

const T0: Instante = Instante(1_700_000_000_000);
const T1: Instante = Instante(1_700_000_001_000);
const T2: Instante = Instante(1_700_000_002_000);

/// BD dentro de un directorio temporal propio del test, creado con
/// `create_dir` (falla si ya existe) para no reutilizar rutas ajenas.
/// Se borra completo al soltarse (incluye -wal/-shm).
struct BdTemporal(PathBuf);

impl BdTemporal {
    fn nueva(nombre: &str) -> Self {
        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-core-{}-{}-{nanos}-{nombre}",
            std::process::id(),
            CONTADOR.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&dir).expect("directorio temporal nuevo");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        BdTemporal(dir.join("bd.db"))
    }
}

impl Drop for BdTemporal {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

struct Ids {
    proyecto: ProyectoId,
    hilo: HiloId,
    turno: TurnoId,
    aprobacion: AprobacionId,
    m_usuario: MensajeId,
    m_asistente: MensajeId,
}

/// Proyecto + hilo + mensaje de usuario + turno + salida + aprobacion pendiente.
fn poblar(almacen: &mut Almacen) -> Ids {
    let ids = Ids {
        proyecto: ProyectoId::nuevo(),
        hilo: HiloId::nuevo(),
        turno: TurnoId::nuevo(),
        aprobacion: AprobacionId::nuevo(),
        m_usuario: MensajeId::nuevo(),
        m_asistente: MensajeId::nuevo(),
    };
    let comandos = [
        Comando::CrearProyecto {
            id: ids.proyecto,
            nombre: "aether".into(),
            ruta: "C:/proyectos/aether".into(),
        },
        Comando::CrearHilo {
            id: ids.hilo,
            proyecto: ids.proyecto,
            titulo: "Primer hilo".into(),
            proveedor: "claude".into(),
        },
        Comando::EnviarMensajeUsuario {
            id: ids.m_usuario,
            hilo: ids.hilo,
            contenido: "hola".into(),
        },
        Comando::IniciarTurno {
            id: ids.turno,
            hilo: ids.hilo,
        },
    ];
    for c in comandos {
        almacen.ejecutar(c, T0).expect("comando valido");
    }
    almacen
        .ejecutar(
            Comando::AgregarSalidaAsistente {
                id: ids.m_asistente,
                turno: ids.turno,
                contenido: "listo".into(),
            },
            T1,
        )
        .unwrap();
    almacen
        .ejecutar(
            Comando::PedirAprobacion {
                id: ids.aprobacion,
                turno: ids.turno,
                descripcion: "Ejecutar cargo test".into(),
            },
            T1,
        )
        .unwrap();
    ids
}

// ---------- abrir, WAL y migraciones ----------

#[test]
fn en_memoria_aplica_migraciones() {
    let almacen = Almacen::en_memoria().unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 1);
    assert!(almacen.listar_proyectos().unwrap().is_empty());
    assert!(almacen.eventos_desde(0).unwrap().is_empty());
}

#[test]
fn archivo_usa_wal_y_migrar_dos_veces_no_falla() {
    let bd = BdTemporal::nueva("wal");
    {
        let almacen = Almacen::abrir(&bd.0).unwrap();
        assert_eq!(almacen.modo_diario().unwrap().to_lowercase(), "wal");
        assert_eq!(almacen.version_esquema().unwrap(), 1);
    }
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 1);
    assert_eq!(almacen.modo_diario().unwrap().to_lowercase(), "wal");
}

// ---------- log de eventos append-only ----------

#[test]
fn commit_agrega_eventos_con_seq_creciente_y_json_decodificable() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let proyecto = ProyectoId::nuevo();
    let confirmados = almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: proyecto,
                nombre: "aether".into(),
                ruta: "C:/a".into(),
            },
            T0,
        )
        .unwrap();
    assert_eq!(confirmados.len(), 1);
    assert_eq!(confirmados[0].creado, T0);
    assert_eq!(confirmados[0].evento.tipo(), "proyecto_creado");

    let hilo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "h".into(),
                proveedor: "claude".into(),
            },
            T1,
        )
        .unwrap();

    let todos = almacen.eventos_desde(0).unwrap();
    assert_eq!(todos.len(), 2);
    assert!(todos[0].seq < todos[1].seq, "seq creciente");
    assert_eq!(
        todos[0], confirmados[0],
        "lo leido coincide con lo confirmado"
    );
    assert_eq!(todos[1].evento.tipo(), "hilo_creado");
    assert_eq!(todos[1].creado, T1);

    let despues = almacen.eventos_desde(todos[0].seq).unwrap();
    assert_eq!(despues.len(), 1);
    assert_eq!(despues[0].seq, todos[1].seq);
}

// ---------- transaccion atomica ----------

#[test]
fn commit_es_atomico_si_falla_una_proyeccion() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let rx = almacen.suscribir();
    let estado_antes = almacen.estado().clone();
    let proyecto = ProyectoId::nuevo();
    let eventos = vec![
        Evento::ProyectoCreado {
            proyecto: aether_core::dominio::Proyecto {
                id: proyecto,
                nombre: "aether".into(),
                ruta: "C:/a".into(),
            },
        },
        // Mensaje en un hilo que no existe: viola la llave foranea.
        Evento::MensajeAgregado {
            mensaje: Mensaje {
                id: MensajeId::nuevo(),
                hilo: HiloId::nuevo(),
                turno: None,
                rol: Rol::Usuario,
                contenido: "huerfano".into(),
                creado: T0,
            },
        },
    ];
    let resultado = almacen.commit(eventos, T0);
    assert!(resultado.is_err(), "la transaccion debe fallar completa");
    assert!(almacen.eventos_desde(0).unwrap().is_empty(), "sin eventos");
    assert!(
        almacen.listar_proyectos().unwrap().is_empty(),
        "sin proyeccion"
    );
    assert_eq!(almacen.estado(), &estado_antes, "estado en memoria intacto");
    assert_eq!(rx.try_recv(), Err(TryRecvError::Empty), "sin notificacion");
}

#[test]
fn mensaje_con_id_duplicado_revierte_la_transaccion() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let n_eventos = almacen.eventos_desde(0).unwrap().len();
    let repetido = Mensaje {
        id: ids.m_usuario,
        hilo: ids.hilo,
        turno: None,
        rol: Rol::Usuario,
        contenido: "otra vez".into(),
        creado: T2,
    };
    let resultado = almacen.commit(vec![Evento::MensajeAgregado { mensaje: repetido }], T2);
    assert!(resultado.is_err());
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), n_eventos);
    assert_eq!(almacen.mensajes_de_hilo(ids.hilo).unwrap().len(), 2);
}

#[test]
fn comando_invalido_devuelve_error_de_decision_y_no_escribe() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let n_eventos = almacen.eventos_desde(0).unwrap().len();
    let e = almacen
        .ejecutar(
            Comando::IniciarTurno {
                id: TurnoId::nuevo(),
                hilo: ids.hilo,
            },
            T2,
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            ErrorAlmacen::Decision(ErrorDecision::TurnoActivoEnHilo { .. })
        ),
        "{e:?}"
    );
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), n_eventos);
}

// ---------- consultas ----------

#[test]
fn consultas_de_proyectos_hilos_mensajes_y_turno_activo() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);

    let proyectos = almacen.listar_proyectos().unwrap();
    assert_eq!(proyectos.len(), 1);
    assert_eq!(proyectos[0].id, ids.proyecto);
    assert_eq!(proyectos[0].nombre, "aether");
    assert_eq!(proyectos[0].ruta, "C:/proyectos/aether");

    let segundo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: segundo,
                proyecto: ids.proyecto,
                titulo: "Segundo".into(),
                proveedor: "opencode".into(),
            },
            T2,
        )
        .unwrap();
    let hilos: Vec<Hilo> = almacen.hilos_de_proyecto(ids.proyecto).unwrap();
    assert_eq!(
        hilos.iter().map(|h| h.id).collect::<Vec<_>>(),
        vec![ids.hilo, segundo],
        "orden de creacion"
    );
    assert_eq!(hilos[1].proveedor, "opencode");
    assert!(
        almacen
            .hilos_de_proyecto(ProyectoId::nuevo())
            .unwrap()
            .is_empty()
    );

    let mensajes = almacen.mensajes_de_hilo(ids.hilo).unwrap();
    assert_eq!(mensajes.len(), 2);
    assert_eq!(mensajes[0].id, ids.m_usuario);
    assert_eq!(mensajes[0].rol, Rol::Usuario);
    assert_eq!(mensajes[0].turno, None);
    assert_eq!(mensajes[0].creado, T0);
    assert_eq!(mensajes[1].id, ids.m_asistente);
    assert_eq!(mensajes[1].rol, Rol::Asistente);
    assert_eq!(mensajes[1].turno, Some(ids.turno));
    assert_eq!(mensajes[1].contenido, "listo");
    assert!(almacen.mensajes_de_hilo(segundo).unwrap().is_empty());

    let activo = almacen
        .turno_activo(ids.hilo)
        .unwrap()
        .expect("turno activo");
    assert_eq!(activo.id, ids.turno);
    assert_eq!(activo.estado, EstadoTurno::EsperandoAprobacion);
    assert!(almacen.turno_activo(segundo).unwrap().is_none());

    almacen
        .ejecutar(Comando::CancelarTurno { turno: ids.turno }, T2)
        .unwrap();
    assert!(almacen.turno_activo(ids.hilo).unwrap().is_none());
}

// ---------- reabrir conserva el estado ----------

#[test]
fn reabrir_la_bd_conserva_proyecciones_estado_y_seq() {
    let bd = BdTemporal::nueva("reabrir");
    let (ids, ultimo_seq) = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let ids = poblar(&mut almacen);
        let ultimo = almacen.eventos_desde(0).unwrap().last().unwrap().seq;
        (ids, ultimo)
    };

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.listar_proyectos().unwrap().len(), 1);
    assert_eq!(almacen.hilos_de_proyecto(ids.proyecto).unwrap().len(), 1);
    assert_eq!(almacen.mensajes_de_hilo(ids.hilo).unwrap().len(), 2);
    let activo = almacen.turno_activo(ids.hilo).unwrap().unwrap();
    assert_eq!(activo.estado, EstadoTurno::EsperandoAprobacion);

    // El estado en memoria se reconstruye desde las proyecciones.
    let estado = almacen.estado();
    assert!(estado.proyecto(ids.proyecto).is_some());
    assert_eq!(estado.turno_activo(ids.hilo).map(|t| t.id), Some(ids.turno));
    assert_eq!(
        estado.aprobacion(ids.aprobacion).unwrap().estado,
        EstadoAprobacion::Pendiente
    );

    // Las reglas siguen aplicando tras reabrir.
    let e = almacen
        .ejecutar(
            Comando::IniciarTurno {
                id: TurnoId::nuevo(),
                hilo: ids.hilo,
            },
            T2,
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            ErrorAlmacen::Decision(ErrorDecision::TurnoActivoEnHilo { .. })
        ),
        "{e:?}"
    );
    let confirmados = almacen
        .ejecutar(
            Comando::ResolverAprobacion {
                id: ids.aprobacion,
                aprobada: true,
            },
            T2,
        )
        .unwrap();
    assert!(confirmados[0].seq > ultimo_seq, "seq continua tras reabrir");
    let e = almacen
        .ejecutar(
            Comando::ResolverAprobacion {
                id: ids.aprobacion,
                aprobada: false,
            },
            T2,
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            ErrorAlmacen::Decision(ErrorDecision::AprobacionYaResuelta { .. })
        ),
        "{e:?}"
    );
    drop(almacen);

    // Y lo resuelto tambien persiste.
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(
        almacen.estado().aprobacion(ids.aprobacion).unwrap().estado,
        EstadoAprobacion::Aprobada
    );
    assert_eq!(
        almacen.turno_activo(ids.hilo).unwrap().unwrap().estado,
        EstadoTurno::Corriendo
    );
}

// ---------- suscripcion a eventos confirmados ----------

#[test]
fn suscriptores_reciben_eventos_confirmados_en_orden() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let rx1 = almacen.suscribir();
    let rx2 = almacen.suscribir();
    let rx_soltado = almacen.suscribir();
    drop(rx_soltado);

    let ids = poblar(&mut almacen);
    let persistidos = almacen.eventos_desde(0).unwrap();

    let recibidos1: Vec<_> = std::iter::from_fn(|| rx1.try_recv().ok()).collect();
    let recibidos2: Vec<_> = std::iter::from_fn(|| rx2.try_recv().ok()).collect();
    assert_eq!(recibidos1, persistidos, "mismo orden y seq que el log");
    assert_eq!(recibidos2, persistidos);

    // Un comando rechazado no notifica nada.
    let _ = almacen.ejecutar(
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo: ids.hilo,
        },
        T2,
    );
    assert_eq!(rx1.try_recv(), Err(TryRecvError::Empty));
}

// ---------- Proyeccion acotada al padre y triggers append-only ----------

/// Agrega un segundo hilo con su turno corriendo.
fn segundo_hilo(almacen: &mut Almacen, proyecto: ProyectoId) -> (HiloId, TurnoId) {
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "Segundo".into(),
                proveedor: "claude".into(),
            },
            T2,
        )
        .unwrap();
    almacen
        .ejecutar(Comando::IniciarTurno { id: turno, hilo }, T2)
        .unwrap();
    (hilo, turno)
}

#[test]
fn turno_terminado_de_otro_hilo_es_inconsistente_y_hace_rollback() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let (otro_hilo, _) = segundo_hilo(&mut almacen, ids.proyecto);
    let antes = almacen.eventos_desde(0).unwrap().len();
    let r = almacen.commit(
        vec![Evento::TurnoTerminado {
            turno: ids.turno,
            hilo: otro_hilo,
            estado: EstadoTurno::Completado,
            fin: T2,
        }],
        T2,
    );
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(
        almacen.turno_activo(ids.hilo).unwrap().map(|t| t.estado),
        Some(EstadoTurno::EsperandoAprobacion)
    );
}

#[test]
fn segundo_turno_iniciado_sobre_estado_viejo_se_rechaza_y_hace_rollback() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    for c in [
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "aether".into(),
            ruta: "C:/a".into(),
        },
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "h".into(),
            proveedor: "claude".into(),
        },
    ] {
        almacen.ejecutar(c, T0).unwrap();
    }
    let viejo = almacen.estado().clone();
    let primero = TurnoId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: primero, hilo }, T1)
        .unwrap();
    // Decidido sobre el estado anterior al primer turno.
    let segundo = TurnoId::nuevo();
    let eventos =
        aether_core::orquestador::decidir(&viejo, &Comando::IniciarTurno { id: segundo, hilo }, T2)
            .unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let r = almacen.commit(eventos, T2);
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(
        almacen.turno_activo(hilo).unwrap().map(|t| t.id),
        Some(primero)
    );
    assert_eq!(
        almacen.estado().turno_activo(hilo).map(|t| t.id),
        Some(primero)
    );
    assert!(almacen.estado().turno(segundo).is_none());
}

#[test]
fn aprobacion_resuelta_con_turno_ajeno_es_inconsistente_y_hace_rollback() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let (_, otro_turno) = segundo_hilo(&mut almacen, ids.proyecto);
    let antes = almacen.eventos_desde(0).unwrap().len();
    let r = almacen.commit(
        vec![Evento::AprobacionResuelta {
            aprobacion: ids.aprobacion,
            turno: otro_turno,
            estado: EstadoAprobacion::Aprobada,
        }],
        T2,
    );
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
}

#[test]
fn eventos_rechaza_update_y_delete_directos() {
    let bd = BdTemporal::nueva("append_only");
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    poblar(&mut almacen);
    let conn = rusqlite::Connection::open(&bd.0).unwrap();
    let e = conn
        .execute("UPDATE eventos SET tipo = 'x' WHERE seq = 1", [])
        .unwrap_err();
    assert!(e.to_string().contains("append-only"), "{e}");
    let e = conn
        .execute("DELETE FROM eventos WHERE seq = 1", [])
        .unwrap_err();
    assert!(e.to_string().contains("append-only"), "{e}");
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM eventos", [], |f| f.get(0))
        .unwrap();
    assert!(n > 0);
}

#[test]
fn abrir_bd_migrada_no_toma_lock_de_escritura() {
    let bd = BdTemporal::nueva("migrada_con_lock");
    drop(Almacen::abrir(&bd.0).unwrap());
    // Segunda conexion con una transaccion de escritura abierta.
    let mut otra = rusqlite::Connection::open(&bd.0).unwrap();
    let tx = otra
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let almacen = Almacen::abrir(&bd.0).expect("abrir sin esperar el lock");
    assert_eq!(almacen.version_esquema().unwrap(), 1);
    drop(tx);
}

// ---------- concurrencia entre conexiones, aprobaciones, mensajes y suscriptores ----------

#[test]
fn dos_almacenes_sobre_el_mismo_archivo_respetan_un_turno_por_hilo() {
    let bd = BdTemporal::nueva("dos-almacenes");
    let mut a = Almacen::abrir(&bd.0).unwrap();
    let mut b = Almacen::abrir(&bd.0).unwrap();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    a.ejecutar(
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "p".into(),
            ruta: "C:/p".into(),
        },
        T0,
    )
    .unwrap();
    a.ejecutar(
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "h".into(),
            proveedor: "claude".into(),
        },
        T0,
    )
    .unwrap();
    // `b` abrio antes de estas escrituras y su estado en memoria esta viejo.
    a.ejecutar(
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
        T1,
    )
    .unwrap();
    let e = b
        .ejecutar(
            Comando::IniciarTurno {
                id: TurnoId::nuevo(),
                hilo,
            },
            T2,
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            ErrorAlmacen::Decision(ErrorDecision::TurnoActivoEnHilo { .. })
        ),
        "{e:?}"
    );
    assert_eq!(a.eventos_desde(0).unwrap().len(), 3);
}

#[test]
fn segunda_resolucion_de_la_misma_aprobacion_falla_y_la_primera_queda() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let resolver = |estado| Evento::AprobacionResuelta {
        aprobacion: ids.aprobacion,
        turno: ids.turno,
        estado,
    };
    almacen
        .commit(vec![resolver(EstadoAprobacion::Aprobada)], T2)
        .unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let r = almacen.commit(vec![resolver(EstadoAprobacion::Rechazada)], T2);
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(
        almacen.estado().aprobacion(ids.aprobacion).unwrap().estado,
        EstadoAprobacion::Aprobada
    );
}

#[test]
fn mensaje_con_turno_de_otro_hilo_es_inconsistente() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let (otro_hilo, _) = segundo_hilo(&mut almacen, ids.proyecto);
    let antes = almacen.eventos_desde(0).unwrap().len();
    let mensaje = |hilo, turno| Mensaje {
        id: MensajeId::nuevo(),
        hilo,
        turno,
        rol: Rol::Asistente,
        contenido: "x".into(),
        creado: T2,
    };
    let r = almacen.commit(
        vec![Evento::MensajeAgregado {
            mensaje: mensaje(otro_hilo, Some(ids.turno)),
        }],
        T2,
    );
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    // Sin turno y con turno propio siguen permitidos.
    almacen
        .commit(
            vec![
                Evento::MensajeAgregado {
                    mensaje: mensaje(otro_hilo, None),
                },
                Evento::MensajeAgregado {
                    mensaje: mensaje(ids.hilo, Some(ids.turno)),
                },
            ],
            T2,
        )
        .unwrap();
}

#[test]
fn abrir_exige_modo_wal() {
    // ":memory:" por la ruta de archivo no admite WAL (queda en modo "memory").
    let r = Almacen::abrir(":memory:");
    assert!(
        matches!(r, Err(ErrorAlmacen::DatoInvalido(_))),
        "{:?}",
        r.err()
    );
}

#[test]
fn suscriptor_atrasado_se_desconecta_sin_bloquear_el_commit() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let rx = almacen.suscribir();
    let n = aether_core::almacen::CAPACIDAD_SUSCRIPTOR + 10;
    let eventos: Vec<Evento> = (0..n)
        .map(|_| Evento::MensajeAgregado {
            mensaje: Mensaje {
                id: MensajeId::nuevo(),
                hilo: ids.hilo,
                turno: None,
                rol: Rol::Usuario,
                contenido: "m".into(),
                creado: T2,
            },
        })
        .collect();
    almacen.commit(eventos, T2).unwrap();
    let mut ultimo_seq = 0;
    let mut recibidos = 0;
    while let Ok(e) = rx.try_recv() {
        ultimo_seq = e.seq;
        recibidos += 1;
    }
    assert_eq!(recibidos, aether_core::almacen::CAPACIDAD_SUSCRIPTOR);
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert!(rx.atrasada());
    let faltantes = almacen.eventos_desde(ultimo_seq).unwrap();
    assert_eq!(faltantes.len(), 10);
    assert_eq!(faltantes[0].seq, ultimo_seq + 1);
    let total = almacen.eventos_desde(0).unwrap().len() as i64;
    assert_eq!(faltantes[9].seq, total);
}

#[test]
fn suscriptor_normal_ve_disconnected_sin_atraso_al_soltar_el_almacen() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let rx = almacen.suscribir();
    poblar(&mut almacen);
    drop(almacen);
    while rx.try_recv().is_ok() {}
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert!(!rx.atrasada());
}

#[test]
fn escritura_fallida_tras_recarga_no_cambia_el_estado_local() {
    let bd = BdTemporal::nueva("recarga-fallida");
    let mut a = Almacen::abrir(&bd.0).unwrap();
    let mut b = Almacen::abrir(&bd.0).unwrap();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    for comando in [
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "p".into(),
            ruta: "C:/p".into(),
        },
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "h".into(),
            proveedor: "claude".into(),
        },
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
    ] {
        a.ejecutar(comando, T0).unwrap();
    }
    let antes = b.estado().clone();
    let r = b.ejecutar(
        Comando::IniciarTurno {
            id: TurnoId::nuevo(),
            hilo,
        },
        T1,
    );
    assert!(matches!(r, Err(ErrorAlmacen::Decision(_))), "{r:?}");
    assert_eq!(b.estado(), &antes);
    // La recarga sigue pendiente y se aplica con `refrescar`.
    assert!(b.refrescar().unwrap());
    assert_eq!(b.estado(), a.estado());
}

#[test]
fn refrescar_recarga_solo_si_otra_conexion_escribio() {
    let bd = BdTemporal::nueva("refrescar");
    let mut a = Almacen::abrir(&bd.0).unwrap();
    let mut b = Almacen::abrir(&bd.0).unwrap();
    assert!(!b.refrescar().unwrap());
    a.ejecutar(
        Comando::CrearProyecto {
            id: ProyectoId::nuevo(),
            nombre: "p".into(),
            ruta: "C:/p".into(),
        },
        T0,
    )
    .unwrap();
    assert_ne!(b.estado(), a.estado());
    assert!(b.refrescar().unwrap());
    assert_eq!(b.estado(), a.estado());
    assert!(!b.refrescar().unwrap());
}

// ---------- Eventos viejos o repetidos pasados a commit ----------

/// Proyecto + hilo + turno corriendo, sin aprobaciones.
fn turno_corriendo(almacen: &mut Almacen) -> (ProyectoId, HiloId, TurnoId) {
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    for c in [
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "p".into(),
            ruta: "C:/p".into(),
        },
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "h".into(),
            proveedor: "claude".into(),
        },
        Comando::IniciarTurno { id: turno, hilo },
    ] {
        almacen.ejecutar(c, T0).unwrap();
    }
    (proyecto, hilo, turno)
}

/// Decide un comando sobre un estado (posiblemente viejo).
fn decidir_sobre(estado: &Estado, comando: Comando) -> Vec<Evento> {
    aether_core::orquestador::decidir(estado, &comando, T1).unwrap()
}

/// Exige rechazo `Inconsistente` sin eventos nuevos ni cambios en memoria.
fn assert_rechazo_sin_cambios(almacen: &mut Almacen, eventos: Vec<Evento>) {
    let antes = almacen.eventos_desde(0).unwrap().len();
    let estado = almacen.estado().clone();
    let r = almacen.commit(eventos, T2);
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(almacen.estado(), &estado);
}

fn estado_hilo(almacen: &Almacen, proyecto: ProyectoId, hilo: HiloId) -> EstadoHilo {
    almacen
        .hilos_de_proyecto(proyecto)
        .unwrap()
        .into_iter()
        .find(|h| h.id == hilo)
        .unwrap()
        .estado
}

#[test]
fn aprobacion_solicitada_no_pendiente_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo, turno) = turno_corriendo(&mut almacen);
    assert_rechazo_sin_cambios(
        &mut almacen,
        vec![Evento::AprobacionSolicitada {
            aprobacion: Aprobacion {
                id: AprobacionId::nuevo(),
                turno,
                descripcion: "x".into(),
                estado: EstadoAprobacion::Aprobada,
            },
        }],
    );
    assert_eq!(
        almacen.turno_activo(hilo).unwrap().map(|t| t.estado),
        Some(EstadoTurno::Corriendo)
    );
}

#[test]
fn aprobacion_solicitada_sobre_turno_ya_terminado_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo, turno) = turno_corriendo(&mut almacen);
    let viejo = almacen.estado().clone();
    let id = AprobacionId::nuevo();
    let eventos = decidir_sobre(
        &viejo,
        Comando::PedirAprobacion {
            id,
            turno,
            descripcion: "x".into(),
        },
    );
    almacen
        .ejecutar(Comando::TerminarTurno { turno, exito: true }, T1)
        .unwrap();
    assert_rechazo_sin_cambios(&mut almacen, eventos);
    assert!(almacen.turno_activo(hilo).unwrap().is_none());
    assert_eq!(estado_hilo(&almacen, proyecto, hilo), EstadoHilo::Inactivo);
    assert!(almacen.estado().aprobacion(id).is_none());
}

#[test]
fn aprobacion_solicitada_sobre_turno_ya_esperando_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, _, turno) = turno_corriendo(&mut almacen);
    let viejo = almacen.estado().clone();
    let segunda = AprobacionId::nuevo();
    let eventos = decidir_sobre(
        &viejo,
        Comando::PedirAprobacion {
            id: segunda,
            turno,
            descripcion: "segunda".into(),
        },
    );
    almacen
        .ejecutar(
            Comando::PedirAprobacion {
                id: AprobacionId::nuevo(),
                turno,
                descripcion: "primera".into(),
            },
            T1,
        )
        .unwrap();
    assert_rechazo_sin_cambios(&mut almacen, eventos);
    assert!(almacen.estado().aprobacion(segunda).is_none());
}

#[test]
fn aprobacion_resuelta_como_pendiente_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    assert_rechazo_sin_cambios(
        &mut almacen,
        vec![Evento::AprobacionResuelta {
            aprobacion: ids.aprobacion,
            turno: ids.turno,
            estado: EstadoAprobacion::Pendiente,
        }],
    );
    // Sigue pendiente y se puede resolver despues.
    almacen
        .ejecutar(
            Comando::ResolverAprobacion {
                id: ids.aprobacion,
                aprobada: true,
            },
            T2,
        )
        .unwrap();
}

#[test]
fn turno_terminado_con_estado_no_terminal_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo, turno) = turno_corriendo(&mut almacen);
    assert_rechazo_sin_cambios(
        &mut almacen,
        vec![Evento::TurnoTerminado {
            turno,
            hilo,
            estado: EstadoTurno::Corriendo,
            fin: T2,
        }],
    );
    assert_eq!(
        almacen.turno_activo(hilo).unwrap().map(|t| t.id),
        Some(turno)
    );
    assert_eq!(estado_hilo(&almacen, proyecto, hilo), EstadoHilo::Ocupado);
}

#[test]
fn turno_terminado_repetido_no_reescribe_el_estado_final() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, _, turno) = turno_corriendo(&mut almacen);
    let viejo = almacen.estado().clone();
    let eventos = decidir_sobre(&viejo, Comando::TerminarTurno { turno, exito: true });
    almacen
        .ejecutar(Comando::CancelarTurno { turno }, T1)
        .unwrap();
    assert_rechazo_sin_cambios(&mut almacen, eventos);
    assert_eq!(
        almacen.estado().turno(turno).map(|t| t.estado),
        Some(EstadoTurno::Cancelado)
    );
}

#[test]
fn turno_terminado_viejo_no_libera_el_hilo_de_un_turno_nuevo() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo, primero) = turno_corriendo(&mut almacen);
    let viejo = almacen.estado().clone();
    let eventos = decidir_sobre(
        &viejo,
        Comando::TerminarTurno {
            turno: primero,
            exito: false,
        },
    );
    almacen
        .ejecutar(
            Comando::TerminarTurno {
                turno: primero,
                exito: true,
            },
            T1,
        )
        .unwrap();
    let segundo = TurnoId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: segundo, hilo }, T1)
        .unwrap();
    assert_rechazo_sin_cambios(&mut almacen, eventos);
    assert_eq!(
        almacen.turno_activo(hilo).unwrap().map(|t| t.id),
        Some(segundo)
    );
    assert_eq!(estado_hilo(&almacen, proyecto, hilo), EstadoHilo::Ocupado);
    assert_eq!(
        almacen.estado().turno(primero).map(|t| t.estado),
        Some(EstadoTurno::Completado)
    );
}

// ---------- Permisos del archivo de la BD ----------

#[cfg(unix)]
fn modo(ruta: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(ruta).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn abrir_crea_la_bd_con_permisos_0600() {
    let bd = BdTemporal::nueva("permisos-nueva");
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    poblar(&mut almacen);
    assert_eq!(modo(&bd.0), 0o600);
    // SQLite crea -wal/-shm con el modo del archivo principal.
    for sufijo in ["-wal", "-shm"] {
        let mut r = bd.0.clone().into_os_string();
        r.push(sufijo);
        let r = PathBuf::from(r);
        if r.exists() {
            assert_eq!(modo(&r), 0o600, "{}", r.display());
        }
    }
}

#[cfg(unix)]
#[test]
fn abrir_ajusta_a_0600_una_bd_existente() {
    use std::os::unix::fs::PermissionsExt;
    let bd = BdTemporal::nueva("permisos-existente");
    drop(Almacen::abrir(&bd.0).unwrap());
    std::fs::set_permissions(&bd.0, std::fs::Permissions::from_mode(0o644)).unwrap();
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 1);
    assert_eq!(modo(&bd.0), 0o600);
}

//! Tests del almacen SQLite y la suscripcion.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{SystemTime, UNIX_EPOCH};

use aether_core::almacen::{Almacen, ErrorAlmacen, TamanoEstado};
use aether_core::dominio::{
    Aprobacion, EstadoAprobacion, EstadoCuota, EstadoHilo, EstadoTurno, Hilo, Instante, Mensaje,
    Rol,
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
    assert_eq!(almacen.version_esquema().unwrap(), 3);
    assert!(almacen.listar_proyectos().unwrap().is_empty());
    assert!(almacen.eventos_desde(0).unwrap().is_empty());
}

#[test]
fn archivo_usa_wal_y_migrar_dos_veces_no_falla() {
    let bd = BdTemporal::nueva("wal");
    {
        let almacen = Almacen::abrir(&bd.0).unwrap();
        assert_eq!(almacen.modo_diario().unwrap().to_lowercase(), "wal");
        assert_eq!(almacen.version_esquema().unwrap(), 3);
    }
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 3);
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

#[test]
fn ejecutar_varios_revierte_todo_si_falla_un_comando() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let ids = poblar(&mut almacen);
    let n_eventos = almacen.eventos_desde(0).unwrap().len();
    let n_mensajes = almacen.mensajes_de_hilo(ids.hilo).unwrap().len();
    let e = almacen
        .ejecutar_varios(
            &[
                Comando::EnviarMensajeUsuario {
                    id: MensajeId::nuevo(),
                    hilo: ids.hilo,
                    contenido: "otro".into(),
                },
                Comando::IniciarTurno {
                    id: TurnoId::nuevo(),
                    hilo: ids.hilo,
                },
            ],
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
    assert_eq!(
        almacen.mensajes_de_hilo(ids.hilo).unwrap().len(),
        n_mensajes
    );
}

#[test]
fn ejecutar_varios_aplica_en_orden_sobre_el_estado_intermedio() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    let confirmados = almacen
        .ejecutar_varios(
            &[
                Comando::CrearProyecto {
                    id: proyecto,
                    nombre: "aether".into(),
                    ruta: "C:/proyectos/aether".into(),
                },
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo: "hilo".into(),
                    proveedor: "claude".into(),
                },
                Comando::EnviarMensajeUsuario {
                    id: MensajeId::nuevo(),
                    hilo,
                    contenido: "hola".into(),
                },
                Comando::IniciarTurno { id: turno, hilo },
                Comando::TerminarTurno { turno, exito: true },
            ],
            T0,
        )
        .expect("comandos validos");
    assert_eq!(confirmados.len(), 5);
    assert!(confirmados.windows(2).all(|w| w[0].seq < w[1].seq));
    assert_eq!(almacen.mensajes_de_hilo(hilo).unwrap().len(), 1);
    assert!(almacen.estado().turno_activo(hilo).is_none());
    let turnos = almacen.turnos_de_hilo(hilo).unwrap();
    assert_eq!(turnos.len(), 1);
    assert_eq!(turnos[0].estado, EstadoTurno::Completado);
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), 5);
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
        almacen
            .aprobaciones_de_turno(ids.turno)
            .unwrap()
            .iter()
            .find(|a| a.id == ids.aprobacion)
            .map(|a| a.estado),
        Some(EstadoAprobacion::Aprobada)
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
    assert_eq!(almacen.version_esquema().unwrap(), 3);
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
        almacen
            .aprobaciones_de_turno(ids.turno)
            .unwrap()
            .iter()
            .find(|a| a.id == ids.aprobacion)
            .map(|a| a.estado),
        Some(EstadoAprobacion::Aprobada)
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
    let (_, hilo, turno) = turno_corriendo(&mut almacen);
    let viejo = almacen.estado().clone();
    let eventos = decidir_sobre(&viejo, Comando::TerminarTurno { turno, exito: true });
    almacen
        .ejecutar(Comando::CancelarTurno { turno }, T1)
        .unwrap();
    assert_rechazo_sin_cambios(&mut almacen, eventos);
    assert_eq!(
        almacen
            .turnos_de_hilo(hilo)
            .unwrap()
            .iter()
            .find(|t| t.id == turno)
            .map(|t| t.estado),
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
        almacen
            .turnos_de_hilo(hilo)
            .unwrap()
            .iter()
            .find(|t| t.id == primero)
            .map(|t| t.estado),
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
    assert_eq!(almacen.version_esquema().unwrap(), 3);
    assert_eq!(modo(&bd.0), 0o600);
}

// ---------- Estado acotado en memoria y consultas historicas ----------

/// Crea un proyecto y un hilo listos para ejecutar turnos.
fn crear_proyecto_y_hilo(almacen: &mut Almacen) -> (ProyectoId, HiloId) {
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: proyecto,
                nombre: "aether".into(),
                ruta: "C:/proyectos/aether".into(),
            },
            T0,
        )
        .unwrap();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "Principal".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    (proyecto, hilo)
}

/// Agrega un hilo adicional al proyecto indicado.
fn agregar_hilo(almacen: &mut Almacen, proyecto: ProyectoId, titulo: &str) -> HiloId {
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: titulo.into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    hilo
}

/// Ejecuta un turno completo con una aprobacion y lo cierra en el estado final indicado.
fn ejecutar_turno_cerrado(
    almacen: &mut Almacen,
    hilo: HiloId,
    final_esperado: EstadoTurno,
) -> (TurnoId, AprobacionId) {
    let turno = TurnoId::nuevo();
    let aprobacion = AprobacionId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: turno, hilo }, T0)
        .unwrap();
    almacen
        .ejecutar(
            Comando::PedirAprobacion {
                id: aprobacion,
                turno,
                descripcion: "Ejecutar herramienta".into(),
            },
            T1,
        )
        .unwrap();
    match final_esperado {
        EstadoTurno::Completado => {
            almacen
                .ejecutar(
                    Comando::ResolverAprobacion {
                        id: aprobacion,
                        aprobada: true,
                    },
                    T1,
                )
                .unwrap();
            almacen
                .ejecutar(Comando::TerminarTurno { turno, exito: true }, T2)
                .unwrap();
        }
        EstadoTurno::Fallido => {
            almacen
                .ejecutar(
                    Comando::ResolverAprobacion {
                        id: aprobacion,
                        aprobada: false,
                    },
                    T1,
                )
                .unwrap();
            almacen
                .ejecutar(
                    Comando::TerminarTurno {
                        turno,
                        exito: false,
                    },
                    T2,
                )
                .unwrap();
        }
        EstadoTurno::Cancelado => {
            almacen
                .ejecutar(Comando::CancelarTurno { turno }, T2)
                .unwrap();
        }
        otro => panic!("estado terminal esperado, recibido {otro:?}"),
    }
    (turno, aprobacion)
}

#[test]
fn estado_en_memoria_no_retiene_turnos_terminados_ni_aprobaciones_resueltas() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo_historial) = crear_proyecto_y_hilo(&mut almacen);
    let hilo_activo = agregar_hilo(&mut almacen, proyecto, "Activo");

    let mut muestras_turnos = Vec::new();
    let mut muestras_aprobaciones = Vec::new();
    for i in 0..30 {
        let final_turno = match i % 3 {
            0 => EstadoTurno::Completado,
            1 => EstadoTurno::Fallido,
            _ => EstadoTurno::Cancelado,
        };
        let (t, a) = ejecutar_turno_cerrado(&mut almacen, hilo_historial, final_turno);
        if i < 3 {
            muestras_turnos.push(t);
            muestras_aprobaciones.push(a);
        }
    }

    // Deja un turno activo con una aprobacion pendiente en el segundo hilo.
    let turno_activo = TurnoId::nuevo();
    let aprobacion_pendiente = AprobacionId::nuevo();
    almacen
        .ejecutar(
            Comando::IniciarTurno {
                id: turno_activo,
                hilo: hilo_activo,
            },
            T0,
        )
        .unwrap();
    almacen
        .ejecutar(
            Comando::PedirAprobacion {
                id: aprobacion_pendiente,
                turno: turno_activo,
                descripcion: "Pendiente".into(),
            },
            T1,
        )
        .unwrap();

    assert_eq!(
        almacen.tamano_estado(),
        TamanoEstado {
            proyectos: 1,
            hilos: 2,
            turnos: 1,
            aprobaciones: 1,
        }
    );
    let estado = almacen.estado();
    assert_eq!(
        estado.turno(turno_activo).map(|t| t.estado),
        Some(EstadoTurno::EsperandoAprobacion)
    );
    assert_eq!(
        estado.aprobacion(aprobacion_pendiente).map(|a| a.estado),
        Some(EstadoAprobacion::Pendiente)
    );
    for t in muestras_turnos {
        assert!(estado.turno(t).is_none(), "turno terminado retenido: {t}");
    }
    for a in muestras_aprobaciones {
        assert!(
            estado.aprobacion(a).is_none(),
            "aprobacion resuelta retenida: {a}"
        );
    }
}

#[test]
fn reabrir_bd_con_historial_carga_solo_turnos_activos_y_aprobaciones_pendientes() {
    let bd = BdTemporal::nueva("reabrir-acotado");
    let (t_cerrado, a_cerrada, t_corriendo, a_resuelta_en_activo, t_esperando, a_pendiente) = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (proyecto, hilo_historial) = crear_proyecto_y_hilo(&mut almacen);
        let hilo_corriendo = agregar_hilo(&mut almacen, proyecto, "Corriendo");
        let hilo_esperando = agregar_hilo(&mut almacen, proyecto, "Esperando");

        let (t_cerrado, a_cerrada) =
            ejecutar_turno_cerrado(&mut almacen, hilo_historial, EstadoTurno::Completado);
        for i in 1..40 {
            let fin = match i % 3 {
                0 => EstadoTurno::Completado,
                1 => EstadoTurno::Fallido,
                _ => EstadoTurno::Cancelado,
            };
            ejecutar_turno_cerrado(&mut almacen, hilo_historial, fin);
        }

        // Turno activo corriendo que ya tuvo una aprobacion resuelta.
        let t_corriendo = TurnoId::nuevo();
        let a_resuelta_en_activo = AprobacionId::nuevo();
        almacen
            .ejecutar(
                Comando::IniciarTurno {
                    id: t_corriendo,
                    hilo: hilo_corriendo,
                },
                T0,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a_resuelta_en_activo,
                    turno: t_corriendo,
                    descripcion: "Paso previo".into(),
                },
                T1,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::ResolverAprobacion {
                    id: a_resuelta_en_activo,
                    aprobada: true,
                },
                T1,
            )
            .unwrap();

        // Turno activo esperando aprobacion pendiente.
        let t_esperando = TurnoId::nuevo();
        let a_pendiente = AprobacionId::nuevo();
        almacen
            .ejecutar(
                Comando::IniciarTurno {
                    id: t_esperando,
                    hilo: hilo_esperando,
                },
                T0,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a_pendiente,
                    turno: t_esperando,
                    descripcion: "Aprobar comando".into(),
                },
                T1,
            )
            .unwrap();

        (
            t_cerrado,
            a_cerrada,
            t_corriendo,
            a_resuelta_en_activo,
            t_esperando,
            a_pendiente,
        )
    };

    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(
        almacen.tamano_estado(),
        TamanoEstado {
            proyectos: 1,
            hilos: 3,
            turnos: 2,
            aprobaciones: 1,
        }
    );
    let estado = almacen.estado();
    assert_eq!(
        estado.turno(t_corriendo).map(|t| t.estado),
        Some(EstadoTurno::Corriendo)
    );
    assert_eq!(
        estado.turno(t_esperando).map(|t| t.estado),
        Some(EstadoTurno::EsperandoAprobacion)
    );
    assert_eq!(
        estado.aprobacion(a_pendiente).map(|a| a.estado),
        Some(EstadoAprobacion::Pendiente)
    );
    assert!(estado.turno(t_cerrado).is_none());
    assert!(estado.aprobacion(a_cerrada).is_none());
    assert!(estado.aprobacion(a_resuelta_en_activo).is_none());
}

#[test]
fn consultas_bajo_demanda_devuelven_historial_completo_de_turnos_y_aprobaciones() {
    let bd = BdTemporal::nueva("consultas-historial");
    let (hilo, hilo_vacio, t1, a1, a2, t2, t3, a3, t4, a4) = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (proyecto, hilo) = crear_proyecto_y_hilo(&mut almacen);
        let hilo_vacio = agregar_hilo(&mut almacen, proyecto, "Vacio");

        // Turno 1: completado con dos aprobaciones (aprobada y rechazada).
        let t1 = TurnoId::nuevo();
        let a1 = AprobacionId::nuevo();
        let a2 = AprobacionId::nuevo();
        almacen
            .ejecutar(Comando::IniciarTurno { id: t1, hilo }, T0)
            .unwrap();
        almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a1,
                    turno: t1,
                    descripcion: "Primera".into(),
                },
                T0,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::ResolverAprobacion {
                    id: a1,
                    aprobada: true,
                },
                T0,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a2,
                    turno: t1,
                    descripcion: "Segunda".into(),
                },
                T1,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::ResolverAprobacion {
                    id: a2,
                    aprobada: false,
                },
                T1,
            )
            .unwrap();
        almacen
            .ejecutar(
                Comando::TerminarTurno {
                    turno: t1,
                    exito: true,
                },
                T1,
            )
            .unwrap();

        // Turno 2: fallido sin aprobaciones.
        let t2 = TurnoId::nuevo();
        almacen
            .ejecutar(Comando::IniciarTurno { id: t2, hilo }, T1)
            .unwrap();
        almacen
            .ejecutar(
                Comando::TerminarTurno {
                    turno: t2,
                    exito: false,
                },
                T2,
            )
            .unwrap();

        // Turno 3: cancelado con aprobacion rechazada al cancelar.
        let t3 = TurnoId::nuevo();
        let a3 = AprobacionId::nuevo();
        almacen
            .ejecutar(Comando::IniciarTurno { id: t3, hilo }, T2)
            .unwrap();
        almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a3,
                    turno: t3,
                    descripcion: "Cancelada".into(),
                },
                T2,
            )
            .unwrap();
        almacen
            .ejecutar(Comando::CancelarTurno { turno: t3 }, T2)
            .unwrap();

        // Turno 4: activo esperando aprobacion pendiente.
        let t4 = TurnoId::nuevo();
        let a4 = AprobacionId::nuevo();
        almacen
            .ejecutar(Comando::IniciarTurno { id: t4, hilo }, T2)
            .unwrap();
        almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a4,
                    turno: t4,
                    descripcion: "Pendiente".into(),
                },
                T2,
            )
            .unwrap();

        let verificar = |almacen: &Almacen| {
            let turnos = almacen.turnos_de_hilo(hilo).unwrap();
            assert_eq!(
                turnos.iter().map(|t| t.id).collect::<Vec<_>>(),
                vec![t1, t2, t3, t4]
            );
            assert_eq!(
                turnos.iter().map(|t| t.estado).collect::<Vec<_>>(),
                vec![
                    EstadoTurno::Completado,
                    EstadoTurno::Fallido,
                    EstadoTurno::Cancelado,
                    EstadoTurno::EsperandoAprobacion,
                ]
            );
            assert_eq!(turnos[0].inicio, T0);
            assert_eq!(turnos[0].fin, Some(T1));
            assert_eq!(turnos[3].fin, None);
            assert!(almacen.turnos_de_hilo(hilo_vacio).unwrap().is_empty());
            assert!(almacen.turnos_de_hilo(HiloId::nuevo()).unwrap().is_empty());

            let aprob_t1 = almacen.aprobaciones_de_turno(t1).unwrap();
            assert_eq!(
                aprob_t1.iter().map(|a| a.id).collect::<Vec<_>>(),
                vec![a1, a2]
            );
            assert_eq!(aprob_t1[0].estado, EstadoAprobacion::Aprobada);
            assert_eq!(aprob_t1[0].descripcion, "Primera");
            assert_eq!(aprob_t1[1].estado, EstadoAprobacion::Rechazada);
            assert_eq!(aprob_t1[1].descripcion, "Segunda");
            assert!(almacen.aprobaciones_de_turno(t2).unwrap().is_empty());

            let aprob_t3 = almacen.aprobaciones_de_turno(t3).unwrap();
            assert_eq!(aprob_t3.len(), 1);
            assert_eq!(aprob_t3[0].id, a3);
            assert_eq!(aprob_t3[0].estado, EstadoAprobacion::Rechazada);

            let aprob_t4 = almacen.aprobaciones_de_turno(t4).unwrap();
            assert_eq!(aprob_t4.len(), 1);
            assert_eq!(aprob_t4[0].id, a4);
            assert_eq!(aprob_t4[0].estado, EstadoAprobacion::Pendiente);

            assert!(
                almacen
                    .aprobaciones_de_turno(TurnoId::nuevo())
                    .unwrap()
                    .is_empty()
            );
        };
        verificar(&almacen);
        (hilo, hilo_vacio, t1, a1, a2, t2, t3, a3, t4, a4)
    };

    // Las mismas consultas bajo demanda funcionan tras reabrir la BD.
    let almacen = Almacen::abrir(&bd.0).unwrap();
    let turnos = almacen.turnos_de_hilo(hilo).unwrap();
    assert_eq!(
        turnos.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![t1, t2, t3, t4]
    );
    assert_eq!(turnos[0].estado, EstadoTurno::Completado);
    assert_eq!(turnos[1].estado, EstadoTurno::Fallido);
    assert_eq!(turnos[2].estado, EstadoTurno::Cancelado);
    assert_eq!(turnos[3].estado, EstadoTurno::EsperandoAprobacion);
    assert!(almacen.turnos_de_hilo(hilo_vacio).unwrap().is_empty());

    let aprob_t1 = almacen.aprobaciones_de_turno(t1).unwrap();
    assert_eq!(
        aprob_t1.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![a1, a2]
    );
    assert_eq!(almacen.aprobaciones_de_turno(t3).unwrap()[0].id, a3);
    assert_eq!(almacen.aprobaciones_de_turno(t4).unwrap()[0].id, a4);
}

#[test]
fn errores_de_decision_sobre_entidades_cerradas_se_mantienen_sin_retenerlas_en_memoria() {
    let bd = BdTemporal::nueva("errores-entidades-cerradas");
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let (t_completado, a_aprobada) =
        ejecutar_turno_cerrado(&mut almacen, hilo, EstadoTurno::Completado);
    let (t_cancelado, a_rechazada) =
        ejecutar_turno_cerrado(&mut almacen, hilo, EstadoTurno::Cancelado);

    let verificar = |almacen: &mut Almacen| {
        assert_eq!(almacen.tamano_estado().turnos, 0);
        assert_eq!(almacen.tamano_estado().aprobaciones, 0);
        let eventos_antes = almacen.eventos_desde(0).unwrap().len();

        let e = almacen
            .ejecutar(
                Comando::ResolverAprobacion {
                    id: a_aprobada,
                    aprobada: false,
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::AprobacionYaResuelta(id)) if id == a_aprobada),
            "{e:?}"
        );

        let e = almacen
            .ejecutar(
                Comando::ResolverAprobacion {
                    id: a_rechazada,
                    aprobada: true,
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::AprobacionYaResuelta(id)) if id == a_rechazada),
            "{e:?}"
        );

        let inexistente_a = AprobacionId::nuevo();
        let e = almacen
            .ejecutar(
                Comando::ResolverAprobacion {
                    id: inexistente_a,
                    aprobada: true,
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::AprobacionNoExiste(id)) if id == inexistente_a),
            "{e:?}"
        );

        let e = almacen
            .ejecutar(
                Comando::TerminarTurno {
                    turno: t_completado,
                    exito: false,
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoYaTerminado(id)) if id == t_completado),
            "{e:?}"
        );

        let e = almacen
            .ejecutar(Comando::CancelarTurno { turno: t_cancelado }, T2)
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoYaTerminado(id)) if id == t_cancelado),
            "{e:?}"
        );

        let inexistente_t = TurnoId::nuevo();
        let e = almacen
            .ejecutar(
                Comando::CancelarTurno {
                    turno: inexistente_t,
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoNoExiste(id)) if id == inexistente_t),
            "{e:?}"
        );

        let e = almacen
            .ejecutar(
                Comando::AgregarSalidaAsistente {
                    id: MensajeId::nuevo(),
                    turno: t_completado,
                    contenido: "tarde".into(),
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoNoCorriendo(id)) if id == t_completado),
            "{e:?}"
        );

        let e = almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: AprobacionId::nuevo(),
                    turno: t_completado,
                    descripcion: "tarde".into(),
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoNoCorriendo(id)) if id == t_completado),
            "{e:?}"
        );

        // Precedencia: sobre turno cerrado con id de aprobacion ya usado prevalece AprobacionYaExiste.
        let e = almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a_aprobada,
                    turno: t_completado,
                    descripcion: "duplicada".into(),
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::AprobacionYaExiste(id)) if id == a_aprobada),
            "{e:?}"
        );

        let e = almacen
            .ejecutar(
                Comando::IniciarTurno {
                    id: t_completado,
                    hilo,
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoYaExiste(id)) if id == t_completado),
            "{e:?}"
        );

        assert_eq!(
            almacen.eventos_desde(0).unwrap().len(),
            eventos_antes,
            "los rechazos no deben escribir eventos"
        );

        // Reutilizar el id de una aprobacion ya resuelta sobre un turno activo nuevo.
        let t_activo = TurnoId::nuevo();
        almacen
            .ejecutar(Comando::IniciarTurno { id: t_activo, hilo }, T2)
            .unwrap();
        let e = almacen
            .ejecutar(
                Comando::PedirAprobacion {
                    id: a_aprobada,
                    turno: t_activo,
                    descripcion: "duplicada".into(),
                },
                T2,
            )
            .unwrap_err();
        assert!(
            matches!(e, ErrorAlmacen::Decision(ErrorDecision::AprobacionYaExiste(id)) if id == a_aprobada),
            "{e:?}"
        );
        almacen
            .ejecutar(
                Comando::TerminarTurno {
                    turno: t_activo,
                    exito: true,
                },
                T2,
            )
            .unwrap();
    };

    verificar(&mut almacen);
    drop(almacen);

    let mut reabierto = Almacen::abrir(&bd.0).unwrap();
    verificar(&mut reabierto);
}

#[test]
fn refrescar_desde_otra_conexion_solo_carga_activos_y_pendientes() {
    let bd = BdTemporal::nueva("refrescar-acotado");
    let mut a = Almacen::abrir(&bd.0).unwrap();
    let mut b = Almacen::abrir(&bd.0).unwrap();

    let (proyecto, hilo_historial) = crear_proyecto_y_hilo(&mut a);
    let hilo_activo = agregar_hilo(&mut a, proyecto, "Activo");

    let (t_cerrado, a_resuelta) =
        ejecutar_turno_cerrado(&mut a, hilo_historial, EstadoTurno::Completado);
    for i in 1..20 {
        let fin = if i % 2 == 0 {
            EstadoTurno::Fallido
        } else {
            EstadoTurno::Cancelado
        };
        ejecutar_turno_cerrado(&mut a, hilo_historial, fin);
    }

    let t_activo = TurnoId::nuevo();
    let a_pendiente = AprobacionId::nuevo();
    a.ejecutar(
        Comando::IniciarTurno {
            id: t_activo,
            hilo: hilo_activo,
        },
        T0,
    )
    .unwrap();
    a.ejecutar(
        Comando::PedirAprobacion {
            id: a_pendiente,
            turno: t_activo,
            descripcion: "Esperando".into(),
        },
        T1,
    )
    .unwrap();

    assert!(b.refrescar().unwrap());
    assert_eq!(
        b.tamano_estado(),
        TamanoEstado {
            proyectos: 1,
            hilos: 2,
            turnos: 1,
            aprobaciones: 1,
        }
    );
    assert_eq!(b.estado(), a.estado());
    assert_eq!(b.turnos_de_hilo(hilo_historial).unwrap().len(), 20);

    let e = b
        .ejecutar(
            Comando::ResolverAprobacion {
                id: a_resuelta,
                aprobada: false,
            },
            T2,
        )
        .unwrap_err();
    assert!(
        matches!(e, ErrorAlmacen::Decision(ErrorDecision::AprobacionYaResuelta(id)) if id == a_resuelta),
        "{e:?}"
    );
    let e = b
        .ejecutar(Comando::CancelarTurno { turno: t_cerrado }, T2)
        .unwrap_err();
    assert!(
        matches!(e, ErrorAlmacen::Decision(ErrorDecision::TurnoYaTerminado(id)) if id == t_cerrado),
        "{e:?}"
    );

    // Cuando `a` cierra el turno activo, `b.refrescar()` tambien lo libera de memoria.
    a.ejecutar(
        Comando::ResolverAprobacion {
            id: a_pendiente,
            aprobada: true,
        },
        T2,
    )
    .unwrap();
    a.ejecutar(
        Comando::TerminarTurno {
            turno: t_activo,
            exito: true,
        },
        T2,
    )
    .unwrap();
    assert!(b.refrescar().unwrap());
    assert_eq!(
        b.tamano_estado(),
        TamanoEstado {
            proyectos: 1,
            hilos: 2,
            turnos: 0,
            aprobaciones: 0,
        }
    );
    assert_eq!(b.estado(), a.estado());
}

// ---------- cuotas por proveedor ----------

/// Esquema v1 tal como lo creaban las versiones anteriores del almacen.
const ESQUEMA_V1_ANTERIOR: &str = "
CREATE TABLE eventos (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    tipo TEXT NOT NULL,
    json TEXT NOT NULL,
    creado INTEGER NOT NULL
);
CREATE TRIGGER eventos_sin_update BEFORE UPDATE ON eventos
BEGIN SELECT RAISE(ABORT, 'eventos es append-only'); END;
CREATE TRIGGER eventos_sin_delete BEFORE DELETE ON eventos
BEGIN SELECT RAISE(ABORT, 'eventos es append-only'); END;
CREATE TABLE proyectos (
    id TEXT PRIMARY KEY,
    nombre TEXT NOT NULL,
    ruta TEXT NOT NULL
);
CREATE TABLE hilos (
    id TEXT PRIMARY KEY,
    proyecto TEXT NOT NULL REFERENCES proyectos(id),
    titulo TEXT NOT NULL,
    proveedor TEXT NOT NULL,
    estado TEXT NOT NULL
);
CREATE TABLE turnos (
    id TEXT PRIMARY KEY,
    hilo TEXT NOT NULL REFERENCES hilos(id),
    estado TEXT NOT NULL,
    inicio INTEGER NOT NULL,
    fin INTEGER
);
CREATE TABLE mensajes (
    id TEXT PRIMARY KEY,
    hilo TEXT NOT NULL REFERENCES hilos(id),
    turno TEXT REFERENCES turnos(id),
    rol TEXT NOT NULL,
    contenido TEXT NOT NULL,
    creado INTEGER NOT NULL
);
CREATE TABLE aprobaciones (
    id TEXT PRIMARY KEY,
    turno TEXT NOT NULL REFERENCES turnos(id),
    descripcion TEXT NOT NULL,
    estado TEXT NOT NULL
);
CREATE INDEX idx_hilos_proyecto ON hilos(proyecto);
CREATE INDEX idx_turnos_hilo ON turnos(hilo);
CREATE UNIQUE INDEX idx_turnos_hilo_activo ON turnos(hilo)
    WHERE estado IN ('corriendo', 'esperando_aprobacion');
CREATE INDEX idx_mensajes_hilo ON mensajes(hilo);
CREATE INDEX idx_aprobaciones_turno ON aprobaciones(turno);
PRAGMA user_version = 1;
";

fn comando_cuota(proveedor: &str, usado_pct: Option<u8>, agotada: bool) -> Comando {
    Comando::ActualizarCuota {
        proveedor: proveedor.into(),
        usado_pct,
        ventana: Some("five_hour".into()),
        reinicio: Some(Instante(1_796_400_000_000)),
        agotada,
        costo_usd: None,
    }
}

#[test]
fn migracion_v1_a_v2_conserva_datos_y_crea_tabla_cuotas() {
    let bd = BdTemporal::nueva("migracion-v1");
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    {
        let conn = rusqlite::Connection::open(&bd.0).unwrap();
        conn.execute_batch(ESQUEMA_V1_ANTERIOR).unwrap();
        conn.execute(
            "INSERT INTO proyectos (id, nombre, ruta) VALUES (?1, 'aether', 'C:/repo')",
            [proyecto.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hilos (id, proyecto, titulo, proveedor, estado)
             VALUES (?1, ?2, 'Hilo previo', 'claude', 'inactivo')",
            [hilo.to_string(), proyecto.to_string()],
        )
        .unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |f| f.get(0))
            .unwrap();
        assert_eq!(version, 1);
    }

    {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        assert_eq!(almacen.version_esquema().unwrap(), 3);
        let proyectos = almacen.listar_proyectos().unwrap();
        assert_eq!(proyectos.len(), 1);
        assert_eq!(proyectos[0].id, proyecto);
        let hilos = almacen.hilos_de_proyecto(proyecto).unwrap();
        assert_eq!(hilos.len(), 1);
        assert_eq!(hilos[0].id, hilo);
        assert_eq!(hilos[0].proveedor, "claude");
        assert!(almacen.listar_cuotas().unwrap().is_empty());
        almacen
            .ejecutar(comando_cuota("claude", Some(42), false), T1)
            .unwrap();
    }

    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 3);
    let cuota = almacen.cuota("claude").unwrap().expect("cuota persistida");
    assert_eq!(cuota.usado_pct, Some(42));
    assert_eq!(cuota.actualizado, T1);
    assert_eq!(almacen.estado().cuota("claude"), Some(&cuota));
    assert!(almacen.estado().hilo(hilo).is_some());
}

#[test]
fn cuotas_persisten_ultima_lectura_por_proveedor_y_notifican_suscriptores() {
    let bd = BdTemporal::nueva("cuotas");
    {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let sub = almacen.suscribir();
        almacen
            .ejecutar(comando_cuota("opencode", Some(30), false), T0)
            .unwrap();
        almacen
            .ejecutar(comando_cuota("Claude", Some(50), false), T0)
            .unwrap();
        let confirmados = almacen
            .ejecutar(comando_cuota("claude", Some(85), false), T1)
            .unwrap();
        assert_eq!(confirmados.len(), 2);
        almacen
            .ejecutar(comando_cuota("antigravity", None, true), T2)
            .unwrap();

        let recibidos: Vec<Evento> = std::iter::from_fn(|| sub.try_recv().ok())
            .map(|c| c.evento)
            .collect();
        let tipos: Vec<&str> = recibidos.iter().map(Evento::tipo).collect();
        assert_eq!(
            tipos,
            vec![
                "cuota_actualizada",
                "cuota_actualizada",
                "cuota_actualizada",
                "aviso_cuota",
                "cuota_actualizada",
                "aviso_cuota",
            ]
        );
        match &recibidos[3] {
            Evento::AvisoCuota { cuota, umbral_pct } => {
                assert_eq!(*umbral_pct, 80);
                assert_eq!(cuota.proveedor, "claude");
                assert_eq!(cuota.usado_pct, Some(85));
            }
            otro => panic!("se esperaba AvisoCuota, llego {otro:?}"),
        }

        let lista = almacen.listar_cuotas().unwrap();
        let nombres: Vec<&str> = lista.iter().map(|c| c.proveedor.as_str()).collect();
        assert_eq!(nombres, vec!["antigravity", "claude", "opencode"]);
        assert_eq!(lista[1].usado_pct, Some(85));
        assert_eq!(lista[1].actualizado, T1);
        assert!(lista[0].agotada);
        assert_eq!(lista[0].usado_pct, None);
    }

    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.estado().cuotas().len(), 3);
    assert_eq!(
        almacen.estado().cuota("claude").and_then(|c| c.usado_pct),
        Some(85)
    );
    assert_eq!(
        almacen.cuota(" CLAUDE ").unwrap().and_then(|c| c.usado_pct),
        Some(85)
    );
    // Ya estaba sobre el umbral al reabrir: una lectura al 90 % no repite el aviso.
    let mut almacen = almacen;
    let confirmados = almacen
        .ejecutar(comando_cuota("claude", Some(90), false), T2)
        .unwrap();
    assert_eq!(confirmados.len(), 1);
}

#[test]
fn proyectar_rechaza_cuota_inconsistente_y_hace_rollback() {
    let mut almacen = Almacen::en_memoria().unwrap();
    almacen
        .ejecutar(comando_cuota("claude", Some(10), false), T0)
        .unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let valida = EstadoCuota {
        proveedor: "claude".into(),
        usado_pct: Some(20),
        ventana: None,
        reinicio: None,
        agotada: false,
        costo_usd: None,
        actualizado: T1,
    };
    let invalidas = [
        EstadoCuota {
            usado_pct: Some(150),
            ..valida.clone()
        },
        EstadoCuota {
            proveedor: String::new(),
            ..valida.clone()
        },
        EstadoCuota {
            costo_usd: Some(f64::NAN),
            ..valida.clone()
        },
    ];
    for cuota in invalidas {
        let err = almacen
            .commit(
                vec![
                    Evento::CuotaActualizada {
                        cuota: valida.clone(),
                    },
                    Evento::CuotaActualizada { cuota },
                ],
                T1,
            )
            .unwrap_err();
        assert!(matches!(err, ErrorAlmacen::Inconsistente(_)), "{err:?}");
    }
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(
        almacen.cuota("claude").unwrap().and_then(|c| c.usado_pct),
        Some(10)
    );
    assert_eq!(
        almacen.estado().cuota("claude").and_then(|c| c.usado_pct),
        Some(10)
    );
}

#[test]
fn cuota_escrita_por_otra_conexion_se_ve_al_refrescar_y_fusiona_sobre_ella() {
    let bd = BdTemporal::nueva("cuotas-concurrencia");
    let mut a = Almacen::abrir(&bd.0).unwrap();
    let mut b = Almacen::abrir(&bd.0).unwrap();
    a.ejecutar(comando_cuota("claude", Some(82), false), T0)
        .unwrap();
    assert!(b.estado().cuota("claude").is_none());
    assert!(b.refrescar().unwrap());
    assert_eq!(
        b.estado().cuota("claude").and_then(|c| c.usado_pct),
        Some(82)
    );
    // `b` decide sobre la lectura de `a`: seguir sobre el umbral no repite el aviso.
    let confirmados = b
        .ejecutar(comando_cuota("claude", Some(84), false), T1)
        .unwrap();
    assert_eq!(confirmados.len(), 1);
    // `a` recarga dentro de su escritura y ve la lectura de `b`.
    let confirmados = a
        .ejecutar(
            Comando::ActualizarCuota {
                proveedor: "claude".into(),
                usado_pct: None,
                ventana: None,
                reinicio: None,
                agotada: false,
                costo_usd: Some(1.5),
            },
            T2,
        )
        .unwrap();
    assert_eq!(confirmados.len(), 1);
    let cuota = a.cuota("claude").unwrap().unwrap();
    assert_eq!(cuota.usado_pct, Some(84));
    assert_eq!(cuota.costo_usd, Some(1.5));
}

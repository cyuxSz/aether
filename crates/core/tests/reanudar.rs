//! Tests de esquema v3: sesion por hilo, turnos interrumpidos y ajustes por proyecto.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aether_core::almacen::{
    AJUSTE_MODELO, AJUSTE_MODO_PERMISOS, AJUSTE_PROVEEDOR, Almacen, ErrorAlmacen, SesionGuardada,
};
use aether_core::dominio::{EstadoAprobacion, EstadoHilo, EstadoTurno, Instante};
use aether_core::ids::{AprobacionId, HiloId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision, Estado, Evento, aplicar, decidir};

const T0: Instante = Instante(1_700_000_000_000);
const T1: Instante = Instante(1_700_000_001_000);
const T2: Instante = Instante(1_700_000_002_000);

/// BD en un directorio temporal propio; se borra al soltarse (incluye -wal/-shm).
struct BdTemporal(PathBuf);

impl BdTemporal {
    fn nueva(nombre: &str) -> Self {
        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-core-v3-{}-{}-{nanos}-{nombre}",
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

fn crear_proyecto_y_hilo(almacen: &mut Almacen) -> (ProyectoId, HiloId) {
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar_varios(
            &[
                Comando::CrearProyecto {
                    id: proyecto,
                    nombre: "demo".into(),
                    ruta: "C:/proyectos/demo".into(),
                },
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo: "Principal".into(),
                    proveedor: "claude".into(),
                },
            ],
            T0,
        )
        .unwrap();
    (proyecto, hilo)
}

fn agregar_hilo(almacen: &mut Almacen, proyecto: ProyectoId) -> HiloId {
    let hilo = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: hilo,
                proyecto,
                titulo: "Otro".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    hilo
}

fn iniciar_turno(almacen: &mut Almacen, hilo: HiloId) -> TurnoId {
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: turno, hilo }, T0)
        .unwrap();
    turno
}

fn pedir_aprobacion(almacen: &mut Almacen, turno: TurnoId) -> AprobacionId {
    let id = AprobacionId::nuevo();
    almacen
        .ejecutar(
            Comando::PedirAprobacion {
                id,
                turno,
                descripcion: "Ejecutar herramienta".into(),
            },
            T1,
        )
        .unwrap();
    id
}

fn turno_persistido(
    almacen: &Almacen,
    hilo: HiloId,
    turno: TurnoId,
) -> aether_core::dominio::Turno {
    almacen
        .turnos_de_hilo(hilo)
        .unwrap()
        .into_iter()
        .find(|t| t.id == turno)
        .expect("turno persistido")
}

fn estado_aprobacion(almacen: &Almacen, turno: TurnoId, id: AprobacionId) -> EstadoAprobacion {
    almacen
        .aprobaciones_de_turno(turno)
        .unwrap()
        .into_iter()
        .find(|a| a.id == id)
        .expect("aprobacion persistida")
        .estado
}

fn ultimo_seq(almacen: &Almacen) -> i64 {
    almacen
        .eventos_desde(0)
        .unwrap()
        .last()
        .map(|e| e.seq)
        .unwrap_or(0)
}

// ---------- 1. migracion v3 ----------

/// Esquema v1 tal como lo dejaban las versiones anteriores.
const ESQUEMA_V1: &str = "
CREATE TABLE eventos (seq INTEGER PRIMARY KEY AUTOINCREMENT, tipo TEXT NOT NULL, json TEXT NOT NULL, creado INTEGER NOT NULL);
CREATE TRIGGER eventos_sin_update BEFORE UPDATE ON eventos BEGIN SELECT RAISE(ABORT, 'eventos es append-only'); END;
CREATE TRIGGER eventos_sin_delete BEFORE DELETE ON eventos BEGIN SELECT RAISE(ABORT, 'eventos es append-only'); END;
CREATE TABLE proyectos (id TEXT PRIMARY KEY, nombre TEXT NOT NULL, ruta TEXT NOT NULL);
CREATE TABLE hilos (id TEXT PRIMARY KEY, proyecto TEXT NOT NULL REFERENCES proyectos(id), titulo TEXT NOT NULL, proveedor TEXT NOT NULL, estado TEXT NOT NULL);
CREATE TABLE turnos (id TEXT PRIMARY KEY, hilo TEXT NOT NULL REFERENCES hilos(id), estado TEXT NOT NULL, inicio INTEGER NOT NULL, fin INTEGER);
CREATE TABLE mensajes (id TEXT PRIMARY KEY, hilo TEXT NOT NULL REFERENCES hilos(id), turno TEXT REFERENCES turnos(id), rol TEXT NOT NULL, contenido TEXT NOT NULL, creado INTEGER NOT NULL);
CREATE TABLE aprobaciones (id TEXT PRIMARY KEY, turno TEXT NOT NULL REFERENCES turnos(id), descripcion TEXT NOT NULL, estado TEXT NOT NULL);
CREATE INDEX idx_hilos_proyecto ON hilos(proyecto);
CREATE INDEX idx_turnos_hilo ON turnos(hilo);
CREATE UNIQUE INDEX idx_turnos_hilo_activo ON turnos(hilo) WHERE estado IN ('corriendo', 'esperando_aprobacion');
CREATE INDEX idx_mensajes_hilo ON mensajes(hilo);
CREATE INDEX idx_aprobaciones_turno ON aprobaciones(turno);
";

#[test]
fn bd_nueva_queda_en_el_esquema_actual() {
    let almacen = Almacen::en_memoria().unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
}

#[test]
fn bd_v1_con_datos_migra_a_la_version_actual_sin_perderlos() {
    let bd = BdTemporal::nueva("migrar-v1");
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    {
        let conn = rusqlite::Connection::open(&bd.0).unwrap();
        let modo: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |f| f.get(0))
            .unwrap();
        assert_eq!(modo.to_ascii_lowercase(), "wal");
        conn.execute_batch(ESQUEMA_V1).unwrap();
        conn.execute(
            "INSERT INTO proyectos (id, nombre, ruta) VALUES (?1, 'demo', 'C:/proyectos/demo')",
            [proyecto.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hilos (id, proyecto, titulo, proveedor, estado)
             VALUES (?1, ?2, 'Principal', 'claude', 'inactivo')",
            [hilo.to_string(), proyecto.to_string()],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
    assert_eq!(almacen.listar_proyectos().unwrap().len(), 1);
    assert!(almacen.estado().hilo(hilo).is_some());
    almacen
        .guardar_sesion_hilo(hilo, "claude", "sesion-1", T1)
        .unwrap();
    almacen
        .fijar_ajuste_proyecto(proyecto, AJUSTE_MODELO, "sonnet")
        .unwrap();
    drop(almacen);

    // Reabrir una BD ya en v4 no vuelve a migrar ni pierde lo nuevo.
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
    assert_eq!(
        almacen.sesion_de_hilo(hilo).unwrap(),
        Some(SesionGuardada {
            tipo: "claude".into(),
            session_id: "sesion-1".into(),
        })
    );
    assert_eq!(
        almacen.ajuste_proyecto(proyecto, AJUSTE_MODELO).unwrap(),
        Some("sonnet".into())
    );
}

#[test]
fn bd_v2_con_cuotas_migra_a_la_version_actual_sin_perderlas() {
    let bd = BdTemporal::nueva("migrar-v2");
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    {
        let conn = rusqlite::Connection::open(&bd.0).unwrap();
        conn.execute_batch(ESQUEMA_V1).unwrap();
        conn.execute_batch(
            "CREATE TABLE cuotas (
                proveedor TEXT PRIMARY KEY,
                usado_pct INTEGER CHECK (usado_pct IS NULL OR (usado_pct >= 0 AND usado_pct <= 100)),
                ventana TEXT,
                reinicio INTEGER,
                agotada INTEGER NOT NULL CHECK (agotada IN (0, 1)),
                costo_usd REAL CHECK (costo_usd IS NULL OR costo_usd >= 0.0),
                actualizado INTEGER NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proyectos (id, nombre, ruta) VALUES (?1, 'demo', 'C:/proyectos/demo')",
            [proyecto.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO hilos (id, proyecto, titulo, proveedor, estado)
             VALUES (?1, ?2, 'Principal', 'claude', 'inactivo')",
            [hilo.to_string(), proyecto.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cuotas (proveedor, usado_pct, agotada, actualizado)
             VALUES ('claude', 40, 0, 7)",
            [],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
    }

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
    assert_eq!(almacen.listar_proyectos().unwrap().len(), 1);
    assert_eq!(
        almacen
            .cuota("claude")
            .unwrap()
            .expect("cuota previa")
            .usado_pct,
        Some(40)
    );
    almacen
        .guardar_sesion_hilo(hilo, "claude", "sesion-2", T1)
        .unwrap();
    assert_eq!(
        almacen.sesion_de_hilo(hilo).unwrap(),
        Some(SesionGuardada {
            tipo: "claude".into(),
            session_id: "sesion-2".into(),
        })
    );
}

#[test]
fn bd_con_esquema_mas_nuevo_se_rechaza() {
    let bd = BdTemporal::nueva("v6");
    {
        let conn = rusqlite::Connection::open(&bd.0).unwrap();
        conn.pragma_update(None, "user_version", 6).unwrap();
    }
    assert!(matches!(
        Almacen::abrir(&bd.0),
        Err(ErrorAlmacen::DatoInvalido(_))
    ));
}

// ---------- 2. sesion del CLI por hilo ----------

#[test]
fn sesion_de_hilo_se_guarda_sobrescribe_y_sobrevive_al_reabrir() {
    let bd = BdTemporal::nueva("sesion");
    let (proyecto, hilo) = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (proyecto, hilo) = crear_proyecto_y_hilo(&mut almacen);
        assert_eq!(almacen.sesion_de_hilo(hilo).unwrap(), None);
        let seq = ultimo_seq(&almacen);

        almacen
            .guardar_sesion_hilo(hilo, "claude", "00000000-0000-4000-8000-000000000001", T1)
            .unwrap();
        almacen
            .guardar_sesion_hilo(hilo, "claude", "00000000-0000-4000-8000-000000000002", T2)
            .unwrap();
        // No es un hecho de dominio: no agrega eventos al log.
        assert_eq!(ultimo_seq(&almacen), seq);
        (proyecto, hilo)
    };

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(
        almacen.sesion_de_hilo(hilo).unwrap(),
        Some(SesionGuardada {
            tipo: "claude".into(),
            session_id: "00000000-0000-4000-8000-000000000002".into(),
        })
    );
    // Cada hilo guarda la suya.
    let otro = agregar_hilo(&mut almacen, proyecto);
    assert_eq!(almacen.sesion_de_hilo(otro).unwrap(), None);
    almacen
        .guardar_sesion_hilo(otro, "acp", "ses_000000000000000000000001", T2)
        .unwrap();
    assert_eq!(
        almacen.sesion_de_hilo(otro).unwrap().map(|s| s.tipo),
        Some("acp".to_owned())
    );
    assert_eq!(
        almacen.sesion_de_hilo(hilo).unwrap().map(|s| s.tipo),
        Some("claude".to_owned())
    );
}

#[test]
fn sesion_de_hilo_valida_hilo_tipo_e_id_sin_escribir() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);

    let r = almacen.guardar_sesion_hilo(HiloId::nuevo(), "claude", "sesion-1", T1);
    assert!(
        matches!(
            r,
            Err(ErrorAlmacen::Decision(ErrorDecision::HiloNoExiste(_)))
        ),
        "{r:?}"
    );

    let largo = "a".repeat(129);
    for id in [
        "",
        "-x",
        "--resume",
        "con espacio",
        "a;b",
        "a/b",
        largo.as_str(),
    ] {
        let r = almacen.guardar_sesion_hilo(hilo, "claude", id, T1);
        assert!(
            matches!(r, Err(ErrorAlmacen::DatoInvalido(_))),
            "{id:?}: {r:?}"
        );
    }
    for tipo in ["", "Claude", "cla ude", "x".repeat(33).as_str()] {
        let r = almacen.guardar_sesion_hilo(hilo, tipo, "sesion-1", T1);
        assert!(
            matches!(r, Err(ErrorAlmacen::DatoInvalido(_))),
            "{tipo:?}: {r:?}"
        );
    }
    assert_eq!(almacen.sesion_de_hilo(hilo).unwrap(), None);

    // Limites validos.
    let maximo = "a".repeat(128);
    almacen
        .guardar_sesion_hilo(hilo, "claude", &maximo, T1)
        .unwrap();
    assert_eq!(
        almacen.sesion_de_hilo(hilo).unwrap().map(|s| s.session_id),
        Some(maximo)
    );
}

// ---------- 3. estado interrumpido ----------

#[test]
fn estado_interrumpido_es_terminal_y_tiene_texto_estable() {
    assert!(EstadoTurno::Interrumpido.es_terminal());
    assert_eq!(EstadoTurno::Interrumpido.como_texto(), "interrumpido");
    assert_eq!(
        EstadoTurno::desde_texto("interrumpido"),
        Some(EstadoTurno::Interrumpido)
    );
    assert_eq!(
        serde_json::to_string(&EstadoTurno::Interrumpido).unwrap(),
        "\"interrumpido\""
    );
}

// ---------- 4. comando InterrumpirTurno ----------

fn estado_con_turno() -> (Estado, HiloId, TurnoId) {
    let mut estado = Estado::default();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    for c in [
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "demo".into(),
            ruta: "C:/proyectos/demo".into(),
        },
        Comando::CrearHilo {
            id: hilo,
            proyecto,
            titulo: "Principal".into(),
            proveedor: "claude".into(),
        },
        Comando::IniciarTurno { id: turno, hilo },
    ] {
        for e in decidir(&estado, &c, T0).unwrap() {
            aplicar(&mut estado, &e);
        }
    }
    (estado, hilo, turno)
}

#[test]
fn interrumpir_turno_rechaza_aprobaciones_pendientes_y_cierra_como_interrumpido() {
    let (mut estado, hilo, turno) = estado_con_turno();
    let aprobacion = AprobacionId::nuevo();
    for e in decidir(
        &estado,
        &Comando::PedirAprobacion {
            id: aprobacion,
            turno,
            descripcion: "Ejecutar herramienta".into(),
        },
        T1,
    )
    .unwrap()
    {
        aplicar(&mut estado, &e);
    }

    let eventos = decidir(&estado, &Comando::InterrumpirTurno { turno }, T2).unwrap();
    assert_eq!(
        eventos,
        vec![
            Evento::AprobacionResuelta {
                aprobacion,
                turno,
                estado: EstadoAprobacion::Rechazada,
            },
            Evento::TurnoTerminado {
                turno,
                hilo,
                estado: EstadoTurno::Interrumpido,
                fin: T2,
            },
        ]
    );
    for e in &eventos {
        aplicar(&mut estado, e);
    }
    assert!(estado.turno_activo(hilo).is_none());
    assert_eq!(estado.hilo(hilo).unwrap().estado, EstadoHilo::Inactivo);

    let r = decidir(&estado, &Comando::InterrumpirTurno { turno }, T2);
    assert_eq!(r, Err(ErrorDecision::TurnoNoExiste(turno)));
    let otro = TurnoId::nuevo();
    assert_eq!(
        decidir(&estado, &Comando::InterrumpirTurno { turno: otro }, T2),
        Err(ErrorDecision::TurnoNoExiste(otro))
    );
}

#[test]
fn interrumpir_turno_cerrado_en_almacen_devuelve_ya_terminado() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let turno = iniciar_turno(&mut almacen, hilo);
    almacen
        .ejecutar(Comando::TerminarTurno { turno, exito: true }, T1)
        .unwrap();
    let r = almacen.ejecutar(Comando::InterrumpirTurno { turno }, T2);
    assert!(
        matches!(
            r,
            Err(ErrorAlmacen::Decision(ErrorDecision::TurnoYaTerminado(t))) if t == turno
        ),
        "{r:?}"
    );
}

// ---------- 5. recuperacion de turnos colgados ----------

#[test]
fn recuperar_cierra_turnos_colgados_como_interrumpidos_de_forma_idempotente() {
    let bd = BdTemporal::nueva("recuperar");
    let (hilo_a, hilo_b, hilo_c, turno_a, turno_b, turno_c, aprobacion_b) = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (proyecto, hilo_a) = crear_proyecto_y_hilo(&mut almacen);
        let hilo_b = agregar_hilo(&mut almacen, proyecto);
        let hilo_c = agregar_hilo(&mut almacen, proyecto);
        // a: corriendo; b: esperando aprobacion; c: ya completado.
        let turno_a = iniciar_turno(&mut almacen, hilo_a);
        let turno_b = iniciar_turno(&mut almacen, hilo_b);
        let aprobacion_b = pedir_aprobacion(&mut almacen, turno_b);
        let turno_c = iniciar_turno(&mut almacen, hilo_c);
        almacen
            .ejecutar(
                Comando::TerminarTurno {
                    turno: turno_c,
                    exito: true,
                },
                T1,
            )
            .unwrap();
        // Cierre abrupto: se suelta el almacen con turnos activos.
        (
            hilo_a,
            hilo_b,
            hilo_c,
            turno_a,
            turno_b,
            turno_c,
            aprobacion_b,
        )
    };

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    // Abrir no cambia nada por si solo.
    assert!(almacen.turno_activo(hilo_a).unwrap().is_some());
    let seq = ultimo_seq(&almacen);

    let mut interrumpidos = almacen.recuperar_turnos_colgados(T2).unwrap();
    interrumpidos.sort();
    let mut esperados = vec![turno_a, turno_b];
    esperados.sort();
    assert_eq!(interrumpidos, esperados);

    for (hilo, turno) in [(hilo_a, turno_a), (hilo_b, turno_b)] {
        let t = turno_persistido(&almacen, hilo, turno);
        assert_eq!(t.estado, EstadoTurno::Interrumpido);
        assert_eq!(t.fin, Some(T2));
        assert!(almacen.turno_activo(hilo).unwrap().is_none());
        assert!(almacen.estado().turno_activo(hilo).is_none());
        assert_eq!(
            almacen.estado().hilo(hilo).unwrap().estado,
            EstadoHilo::Inactivo
        );
    }
    assert_eq!(
        estado_aprobacion(&almacen, turno_b, aprobacion_b),
        EstadoAprobacion::Rechazada
    );
    assert!(almacen.estado().aprobacion(aprobacion_b).is_none());
    let c = turno_persistido(&almacen, hilo_c, turno_c);
    assert_eq!(c.estado, EstadoTurno::Completado);
    assert_eq!(c.fin, Some(T1));
    // Una aprobacion rechazada y dos turnos terminados.
    assert_eq!(ultimo_seq(&almacen), seq + 3);

    // Idempotente: la segunda vez no hay nada que cerrar ni eventos nuevos.
    assert!(almacen.recuperar_turnos_colgados(T2).unwrap().is_empty());
    assert_eq!(ultimo_seq(&almacen), seq + 3);
    drop(almacen);

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.tamano_estado().turnos, 0);
    assert_eq!(almacen.tamano_estado().aprobaciones, 0);
    assert!(almacen.recuperar_turnos_colgados(T2).unwrap().is_empty());
    // El hilo vuelve a admitir turnos.
    iniciar_turno(&mut almacen, hilo_a);
}

#[test]
fn recuperar_sin_turnos_colgados_no_escribe() {
    let mut almacen = Almacen::en_memoria().unwrap();
    assert!(almacen.recuperar_turnos_colgados(T0).unwrap().is_empty());
    crear_proyecto_y_hilo(&mut almacen);
    let seq = ultimo_seq(&almacen);
    assert!(almacen.recuperar_turnos_colgados(T1).unwrap().is_empty());
    assert_eq!(ultimo_seq(&almacen), seq);
}

#[test]
fn recuperar_ve_turnos_abiertos_por_otra_conexion() {
    let bd = BdTemporal::nueva("recuperar-otra");
    let mut a = Almacen::abrir(&bd.0).unwrap();
    let mut b = Almacen::abrir(&bd.0).unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut a);
    let turno = iniciar_turno(&mut a, hilo);
    // `b` no refresco: aun asi debe ver el turno activo dentro de la transaccion.
    assert_eq!(b.recuperar_turnos_colgados(T2).unwrap(), vec![turno]);
    assert_eq!(
        turno_persistido(&b, hilo, turno).estado,
        EstadoTurno::Interrumpido
    );
}

// ---------- 6. ajustes por proyecto ----------

#[test]
fn ajustes_de_proyecto_se_fijan_leen_borran_y_persisten() {
    let bd = BdTemporal::nueva("ajustes");
    let proyecto = {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (proyecto, _) = crear_proyecto_y_hilo(&mut almacen);
        assert_eq!(
            almacen.ajuste_proyecto(proyecto, AJUSTE_PROVEEDOR).unwrap(),
            None
        );
        assert!(almacen.ajustes_de_proyecto(proyecto).unwrap().is_empty());
        let seq = ultimo_seq(&almacen);

        almacen
            .fijar_ajuste_proyecto(proyecto, AJUSTE_PROVEEDOR, "claude")
            .unwrap();
        almacen
            .fijar_ajuste_proyecto(proyecto, AJUSTE_MODELO, "opus")
            .unwrap();
        almacen
            .fijar_ajuste_proyecto(proyecto, AJUSTE_MODELO, "sonnet")
            .unwrap();
        almacen
            .fijar_ajuste_proyecto(proyecto, AJUSTE_MODO_PERMISOS, "default")
            .unwrap();
        // Los ajustes no son hechos de dominio.
        assert_eq!(ultimo_seq(&almacen), seq);
        proyecto
    };

    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(
        almacen.ajustes_de_proyecto(proyecto).unwrap(),
        vec![
            (AJUSTE_MODELO.to_owned(), "sonnet".to_owned()),
            (AJUSTE_MODO_PERMISOS.to_owned(), "default".to_owned()),
            (AJUSTE_PROVEEDOR.to_owned(), "claude".to_owned()),
        ]
    );
    assert!(
        almacen
            .borrar_ajuste_proyecto(proyecto, AJUSTE_MODELO)
            .unwrap()
    );
    assert!(
        !almacen
            .borrar_ajuste_proyecto(proyecto, AJUSTE_MODELO)
            .unwrap()
    );
    assert_eq!(
        almacen.ajuste_proyecto(proyecto, AJUSTE_MODELO).unwrap(),
        None
    );

    // Cada proyecto tiene los suyos.
    let otro = ProyectoId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearProyecto {
                id: otro,
                nombre: "otro".into(),
                ruta: "C:/proyectos/otro".into(),
            },
            T1,
        )
        .unwrap();
    assert!(almacen.ajustes_de_proyecto(otro).unwrap().is_empty());
    assert_eq!(
        almacen.ajuste_proyecto(proyecto, AJUSTE_PROVEEDOR).unwrap(),
        Some("claude".into())
    );
}

#[test]
fn ajustes_de_proyecto_validan_proyecto_clave_y_valor_sin_escribir() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, _) = crear_proyecto_y_hilo(&mut almacen);

    let r = almacen.fijar_ajuste_proyecto(ProyectoId::nuevo(), AJUSTE_MODELO, "sonnet");
    assert!(
        matches!(
            r,
            Err(ErrorAlmacen::Decision(ErrorDecision::ProyectoNoExiste(_)))
        ),
        "{r:?}"
    );

    let larga = "k".repeat(65);
    for clave in ["", "Modelo", "con espacio", "a-b", "ñ", larga.as_str()] {
        let r = almacen.fijar_ajuste_proyecto(proyecto, clave, "x");
        assert!(
            matches!(r, Err(ErrorAlmacen::DatoInvalido(_))),
            "{clave:?}: {r:?}"
        );
    }
    let enorme = "v".repeat(4097);
    for valor in ["", "a\0b", enorme.as_str()] {
        let r = almacen.fijar_ajuste_proyecto(proyecto, AJUSTE_MODELO, valor);
        assert!(matches!(r, Err(ErrorAlmacen::DatoInvalido(_))), "{r:?}");
    }
    assert!(almacen.ajustes_de_proyecto(proyecto).unwrap().is_empty());

    // Limites validos.
    let clave_max = "k".repeat(64);
    let valor_max = "v".repeat(4096);
    almacen
        .fijar_ajuste_proyecto(proyecto, &clave_max, &valor_max)
        .unwrap();
    almacen
        .fijar_ajuste_proyecto(proyecto, "editor.tema_2", "oscuro")
        .unwrap();
    assert_eq!(
        almacen.ajuste_proyecto(proyecto, &clave_max).unwrap(),
        Some(valor_max)
    );
}

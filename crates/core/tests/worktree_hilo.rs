//! Tests de la persistencia del worktree de cada hilo y de los checkpoints por turno.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use aether_core::almacen::{Almacen, ErrorAlmacen};
use aether_core::dominio::{CheckpointTurno, EstadoTurno, Instante, Proyecto, Turno, WorktreeHilo};
use aether_core::ids::{HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision, Estado, Evento, aplicar, decidir};

const T0: Instante = Instante(1_700_000_000_000);
const T1: Instante = Instante(1_700_000_001_000);

#[cfg(windows)]
const RUTA_WT: &str = r"C:\datos\aether\worktrees\hilo-1";
#[cfg(not(windows))]
const RUTA_WT: &str = "/datos/aether/worktrees/hilo-1";
#[cfg(windows)]
const RUTA_OTRA: &str = r"C:\datos\aether\worktrees\otro";
#[cfg(not(windows))]
const RUTA_OTRA: &str = "/datos/aether/worktrees/otro";
const RAMA_WT: &str = "aether/hilo-1";
const COMMIT_A: &str = "0123456789abcdef0123456789abcdef01234567";
const COMMIT_B: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// BD en un directorio temporal propio del test; se borra completo al soltarse.
struct BdTemporal(PathBuf);

impl BdTemporal {
    fn nueva(nombre: &str) -> Self {
        static CONTADOR: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-wt-{}-{}-{nanos}-{nombre}",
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
                    ruta: "/datos/proyectos/demo".into(),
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

fn asignar(hilo: HiloId) -> Comando {
    Comando::AsignarWorktree {
        hilo,
        ruta: RUTA_WT.into(),
        rama: RAMA_WT.into(),
    }
}

fn referencia(hilo: HiloId, numero: u32) -> String {
    format!("refs/aether/checkpoints/{hilo}/{numero}")
}

fn registrar(hilo: HiloId, turno: TurnoId, numero: u32, commit: &str) -> Comando {
    Comando::RegistrarCheckpoint {
        turno,
        numero,
        referencia: referencia(hilo, numero),
        commit: commit.into(),
    }
}

/// Mensaje + turno + checkpoint en una sola transaccion, como al iniciar un turno.
fn iniciar_turno_con_checkpoint(
    almacen: &mut Almacen,
    hilo: HiloId,
    numero: u32,
    commit: &str,
) -> TurnoId {
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar_varios(
            &[
                Comando::EnviarMensajeUsuario {
                    id: MensajeId::nuevo(),
                    hilo,
                    contenido: "cambia algo".into(),
                },
                Comando::IniciarTurno { id: turno, hilo },
                registrar(hilo, turno, numero, commit),
            ],
            T1,
        )
        .unwrap();
    turno
}

fn terminar(almacen: &mut Almacen, turno: TurnoId) {
    almacen
        .ejecutar(Comando::TerminarTurno { turno, exito: true }, T1)
        .unwrap();
}

fn decision(r: Result<Vec<aether_core::almacen::EventoConfirmado>, ErrorAlmacen>) -> ErrorDecision {
    match r {
        Err(ErrorAlmacen::Decision(d)) => d,
        otro => panic!("se esperaba un rechazo de decision: {otro:?}"),
    }
}

// ---------- esquema v4 ----------

/// Esquema v1 tal como lo dejaba la version anterior del almacen.
const ESQUEMA_V1: &str = "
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
CREATE TABLE proyectos (id TEXT PRIMARY KEY, nombre TEXT NOT NULL, ruta TEXT NOT NULL);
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

#[test]
fn bd_nueva_queda_en_la_version_actual() {
    let almacen = Almacen::en_memoria().unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
}

#[test]
fn bd_v1_con_datos_migra_a_la_version_actual_y_los_conserva() {
    let bd = BdTemporal::nueva("v1");
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    let mensaje = MensajeId::nuevo();
    {
        let conn = rusqlite::Connection::open(&bd.0).unwrap();
        conn.execute_batch(ESQUEMA_V1).unwrap();
        conn.execute(
            "INSERT INTO proyectos (id, nombre, ruta) VALUES (?1, 'demo', '/datos/proyectos/demo')",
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
            "INSERT INTO turnos (id, hilo, estado, inicio, fin)
             VALUES (?1, ?2, 'completado', 1, 2)",
            [turno.to_string(), hilo.to_string()],
        )
        .unwrap();
        let evento = Evento::ProyectoCreado {
            proyecto: Proyecto {
                id: proyecto,
                nombre: "demo".into(),
                ruta: "/datos/proyectos/demo".into(),
            },
        };
        conn.execute(
            "INSERT INTO eventos (tipo, json, creado) VALUES (?1, ?2, 1)",
            [evento.tipo(), &serde_json::to_string(&evento).unwrap()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO mensajes (id, hilo, turno, rol, contenido, creado)
             VALUES (?1, ?2, ?3, 'usuario', 'hola', 1)",
            [mensaje.to_string(), hilo.to_string(), turno.to_string()],
        )
        .unwrap();
    }
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
    let eventos = almacen.eventos_desde(0).unwrap();
    assert_eq!(eventos.len(), 1);
    assert_eq!(eventos[0].evento.tipo(), "proyecto_creado");
    let mensajes = almacen.mensajes_de_hilo(hilo).unwrap();
    assert_eq!(mensajes.len(), 1);
    assert_eq!(mensajes[0].id, mensaje);
    assert_eq!(mensajes[0].contenido, "hola");
    assert_eq!(almacen.listar_proyectos().unwrap().len(), 1);
    assert_eq!(almacen.hilos_de_proyecto(proyecto).unwrap().len(), 1);
    assert_eq!(almacen.turnos_de_hilo(hilo).unwrap().len(), 1);
    assert_eq!(almacen.worktree_de_hilo(hilo).unwrap(), None);
    assert!(almacen.checkpoints_de_hilo(hilo).unwrap().is_empty());
    almacen.ejecutar(asignar(hilo), T1).unwrap();
    drop(almacen);
    // Reabrir una BD ya migrada no vuelve a migrar ni falla.
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
    assert!(almacen.worktree_de_hilo(hilo).unwrap().is_some());
}

#[test]
fn bd_v3_con_datos_migra_a_la_version_actual_y_los_conserva() {
    let bd = BdTemporal::nueva("v3-a-v4");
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
            );
            CREATE TABLE sesiones_hilo (
                hilo TEXT PRIMARY KEY REFERENCES hilos(id),
                tipo TEXT NOT NULL,
                session_id TEXT NOT NULL,
                actualizado INTEGER NOT NULL
            );
            CREATE TABLE ajustes_proyecto (
                proyecto TEXT NOT NULL REFERENCES proyectos(id),
                clave TEXT NOT NULL,
                valor TEXT NOT NULL,
                PRIMARY KEY (proyecto, clave)
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proyectos (id, nombre, ruta) VALUES (?1, 'demo', '/datos/proyectos/demo')",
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
        conn.execute(
            "INSERT INTO sesiones_hilo (hilo, tipo, session_id, actualizado)
             VALUES (?1, 'claude', 'sesion-previa', 9)",
            [hilo.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ajustes_proyecto (proyecto, clave, valor) VALUES (?1, 'modelo', 'sonnet')",
            [proyecto.to_string()],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
    }
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(almacen.version_esquema().unwrap(), 5);
    assert_eq!(almacen.listar_proyectos().unwrap().len(), 1);
    assert_eq!(almacen.hilos_de_proyecto(proyecto).unwrap().len(), 1);
    assert_eq!(
        almacen
            .cuota("claude")
            .unwrap()
            .expect("cuota previa")
            .usado_pct,
        Some(40)
    );
    assert_eq!(
        almacen
            .sesion_de_hilo(hilo)
            .unwrap()
            .expect("sesion previa")
            .session_id,
        "sesion-previa"
    );
    assert_eq!(
        almacen.ajuste_proyecto(proyecto, "modelo").unwrap(),
        Some("sonnet".into())
    );
    assert_eq!(almacen.worktree_de_hilo(hilo).unwrap(), None);
    assert!(almacen.checkpoints_de_hilo(hilo).unwrap().is_empty());
    almacen.ejecutar(asignar(hilo), T1).unwrap();
    assert!(almacen.worktree_de_hilo(hilo).unwrap().is_some());
}

#[test]
fn bd_con_version_mas_nueva_se_rechaza() {
    let bd = BdTemporal::nueva("v6");
    {
        let conn = rusqlite::Connection::open(&bd.0).unwrap();
        conn.execute_batch("PRAGMA user_version = 6;").unwrap();
    }
    let r = Almacen::abrir(&bd.0);
    assert!(
        matches!(r, Err(ErrorAlmacen::DatoInvalido(_))),
        "{:?}",
        r.err()
    );
}

// ---------- worktree del hilo ----------

#[test]
fn asignar_worktree_persiste_y_sobrevive_a_reabrir() {
    let bd = BdTemporal::nueva("asignar");
    let hilo;
    {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (_, h) = crear_proyecto_y_hilo(&mut almacen);
        hilo = h;
        assert_eq!(almacen.worktree_de_hilo(hilo).unwrap(), None);
        let confirmados = almacen.ejecutar(asignar(hilo), T1).unwrap();
        assert_eq!(confirmados.len(), 1);
        assert_eq!(confirmados[0].evento.tipo(), "worktree_asignado");
    }
    let almacen = Almacen::abrir(&bd.0).unwrap();
    assert_eq!(
        almacen.worktree_de_hilo(hilo).unwrap(),
        Some(WorktreeHilo {
            hilo,
            ruta: RUTA_WT.into(),
            rama: RAMA_WT.into(),
        })
    );
    let log = almacen.eventos_desde(0).unwrap();
    assert_eq!(log.last().unwrap().evento.tipo(), "worktree_asignado");
}

#[test]
fn worktree_de_un_hilo_no_aparece_en_otro() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let otro = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: otro,
                proyecto,
                titulo: "Otro".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    almacen.ejecutar(asignar(hilo), T1).unwrap();
    assert!(almacen.worktree_de_hilo(hilo).unwrap().is_some());
    assert_eq!(almacen.worktree_de_hilo(otro).unwrap(), None);
}

#[test]
fn asignar_worktree_invalido_se_rechaza_sin_escribir() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let antes = almacen.eventos_desde(0).unwrap().len();

    let e = decision(almacen.ejecutar(asignar(HiloId::nuevo()), T1));
    assert!(matches!(e, ErrorDecision::HiloNoExiste(_)), "{e:?}");

    let e = decision(almacen.ejecutar(
        Comando::AsignarWorktree {
            hilo,
            ruta: "  ".into(),
            rama: RAMA_WT.into(),
        },
        T1,
    ));
    assert!(matches!(e, ErrorDecision::RutaVacia { .. }), "{e:?}");

    let e = decision(almacen.ejecutar(
        Comando::AsignarWorktree {
            hilo,
            ruta: RUTA_WT.into(),
            rama: "".into(),
        },
        T1,
    ));
    assert!(matches!(e, ErrorDecision::NombreVacio { .. }), "{e:?}");

    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(almacen.worktree_de_hilo(hilo).unwrap(), None);
}

#[test]
fn asignar_worktree_con_ruta_o_rama_peligrosa_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let antes = almacen.eventos_desde(0).unwrap().len();
    let rutas = [
        "relativa/wt",
        "wt",
        "/datos/../etc",
        "/datos/./wt",
        "/datos/wt\u{0}x",
        "C:wt",
        r"\\srv\x\wt",
        r"\\.\COM1\wt",
    ];
    #[cfg(windows)]
    let rutas = {
        let mut v = rutas.to_vec();
        v.extend([r"\\?\UNC\srv\x\wt", r"\datos\wt", "/datos/wt"]);
        v
    };
    for ruta in rutas {
        let e = decision(almacen.ejecutar(
            Comando::AsignarWorktree {
                hilo,
                ruta: ruta.into(),
                rama: RAMA_WT.into(),
            },
            T1,
        ));
        assert_eq!(
            e,
            ErrorDecision::WorktreeInvalido { campo: "ruta" },
            "{ruta:?}"
        );
    }
    let ramas = [
        "-rama",
        "a..b",
        "a b",
        "a\tb",
        "a~b",
        "a^b",
        "a:b",
        "a?b",
        "a*b",
        "a[b",
        r"a\b",
        "a@{b",
        "rama/",
        "rama.lock",
        "/rama",
        "a//b",
        "a/.oculta",
        "HEAD",
        "rama.",
        "a./b",
        "a/b.",
    ];
    for rama in ramas {
        let e = decision(almacen.ejecutar(
            Comando::AsignarWorktree {
                hilo,
                ruta: RUTA_WT.into(),
                rama: rama.into(),
            },
            T1,
        ));
        assert_eq!(
            e,
            ErrorDecision::WorktreeInvalido { campo: "rama" },
            "{rama:?}"
        );
    }
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(almacen.worktree_de_hilo(hilo).unwrap(), None);
}

#[test]
fn segundo_worktree_para_el_mismo_hilo_se_rechaza_y_conserva_el_primero() {
    let bd = BdTemporal::nueva("doble");
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    almacen.ejecutar(asignar(hilo), T1).unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let otro = Comando::AsignarWorktree {
        hilo,
        ruta: RUTA_OTRA.into(),
        rama: "aether/otro".into(),
    };
    let e = decision(almacen.ejecutar(otro.clone(), T1));
    assert_eq!(e, ErrorDecision::WorktreeYaAsignado(hilo));
    drop(almacen);
    // Tambien tras reabrir (el estado se reconstruye desde SQLite).
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    let e = decision(almacen.ejecutar(otro, T1));
    assert_eq!(e, ErrorDecision::WorktreeYaAsignado(hilo));
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(
        almacen.worktree_de_hilo(hilo).unwrap().unwrap().ruta,
        RUTA_WT
    );
}

#[test]
fn dos_hilos_no_comparten_ruta_ni_rama() {
    let bd = BdTemporal::nueva("unico");
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    let (_, hilo1) = crear_proyecto_y_hilo(&mut almacen);
    let (_, hilo2) = crear_proyecto_y_hilo(&mut almacen);
    almacen.ejecutar(asignar(hilo1), T1).unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let misma_ruta = Comando::AsignarWorktree {
        hilo: hilo2,
        ruta: RUTA_WT.into(),
        rama: "aether/otro".into(),
    };
    let misma_rama = Comando::AsignarWorktree {
        hilo: hilo2,
        ruta: RUTA_OTRA.into(),
        rama: RAMA_WT.into(),
    };
    for _ in 0..2 {
        let e = decision(almacen.ejecutar(misma_ruta.clone(), T1));
        assert_eq!(e, ErrorDecision::WorktreeRutaEnUso(RUTA_WT.into()));
        let e = decision(almacen.ejecutar(misma_rama.clone(), T1));
        assert_eq!(e, ErrorDecision::WorktreeRamaEnUso(RAMA_WT.into()));
        // Tambien tras reabrir (el estado se reconstruye desde SQLite).
        drop(almacen);
        almacen = Almacen::abrir(&bd.0).unwrap();
    }
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(almacen.worktree_de_hilo(hilo2).unwrap(), None);
    // Valores distintos si se aceptan.
    almacen
        .ejecutar(
            Comando::AsignarWorktree {
                hilo: hilo2,
                ruta: RUTA_OTRA.into(),
                rama: "aether/otro".into(),
            },
            T1,
        )
        .unwrap();
}

#[test]
fn indice_unico_del_esquema_rechaza_ruta_o_rama_repetida() {
    let bd = BdTemporal::nueva("indice");
    let mut almacen = Almacen::abrir(&bd.0).unwrap();
    let (_, hilo1) = crear_proyecto_y_hilo(&mut almacen);
    let (_, hilo2) = crear_proyecto_y_hilo(&mut almacen);
    almacen.ejecutar(asignar(hilo1), T1).unwrap();
    drop(almacen);
    let conn = rusqlite::Connection::open(&bd.0).unwrap();
    let r = conn.execute(
        "INSERT INTO worktrees_hilo (hilo, ruta, rama) VALUES (?1, ?2, 'x')",
        [hilo2.to_string(), RUTA_WT.to_string()],
    );
    assert!(r.is_err());
    let r = conn.execute(
        "INSERT INTO worktrees_hilo (hilo, ruta, rama) VALUES (?1, ?2, ?3)",
        [
            hilo2.to_string(),
            RUTA_OTRA.to_string(),
            RAMA_WT.to_string(),
        ],
    );
    assert!(r.is_err());
}

#[test]
fn ruta_absoluta_de_la_plataforma_se_acepta() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    almacen.ejecutar(asignar(hilo), T1).unwrap();
    assert_eq!(
        almacen.worktree_de_hilo(hilo).unwrap().unwrap().ruta,
        RUTA_WT
    );
}

// ---------- checkpoints por turno ----------

#[test]
fn checkpoint_se_registra_junto_con_el_turno_y_sobrevive_a_reabrir() {
    let bd = BdTemporal::nueva("checkpoint");
    let (hilo, t1, t2);
    {
        let mut almacen = Almacen::abrir(&bd.0).unwrap();
        let (_, h) = crear_proyecto_y_hilo(&mut almacen);
        hilo = h;
        almacen.ejecutar(asignar(hilo), T0).unwrap();
        t1 = iniciar_turno_con_checkpoint(&mut almacen, hilo, 1, COMMIT_A);
        terminar(&mut almacen, t1);
        t2 = iniciar_turno_con_checkpoint(&mut almacen, hilo, 2, COMMIT_B);
        let tipos: Vec<_> = almacen
            .eventos_desde(0)
            .unwrap()
            .iter()
            .map(|e| e.evento.tipo())
            .collect();
        assert!(tipos.contains(&"checkpoint_registrado"), "{tipos:?}");
    }
    let almacen = Almacen::abrir(&bd.0).unwrap();
    let esperado1 = CheckpointTurno {
        turno: t1,
        hilo,
        numero: 1,
        referencia: referencia(hilo, 1),
        commit: COMMIT_A.into(),
    };
    assert_eq!(
        almacen.checkpoint_de_turno(t1).unwrap(),
        Some(esperado1.clone())
    );
    let lista = almacen.checkpoints_de_hilo(hilo).unwrap();
    assert_eq!(lista.len(), 2);
    assert_eq!(lista[0], esperado1);
    assert_eq!(lista[1].turno, t2);
    assert_eq!(lista[1].numero, 2);
    assert_eq!(lista[1].commit, COMMIT_B);
    assert_eq!(almacen.checkpoint_de_turno(TurnoId::nuevo()).unwrap(), None);
}

#[test]
fn checkpoint_invalido_revierte_tambien_el_mensaje_y_el_turno() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let antes = almacen.eventos_desde(0).unwrap().len();
    let turno = TurnoId::nuevo();
    let e = decision(almacen.ejecutar_varios(
        &[
            Comando::EnviarMensajeUsuario {
                id: MensajeId::nuevo(),
                hilo,
                contenido: "hola".into(),
            },
            Comando::IniciarTurno { id: turno, hilo },
            registrar(hilo, turno, 1, "no-es-hex"),
        ],
        T1,
    ));
    assert!(
        matches!(e, ErrorDecision::CheckpointInvalido { .. }),
        "{e:?}"
    );
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert!(almacen.turnos_de_hilo(hilo).unwrap().is_empty());
    assert!(almacen.mensajes_de_hilo(hilo).unwrap().is_empty());
}

#[test]
fn checkpoint_con_datos_invalidos_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: turno, hilo }, T1)
        .unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let buena = referencia(hilo, 1);
    let casos = [
        (buena.clone(), ""),
        (buena.clone(), "xyz"),
        (buena, "0123abc"),
        ("refs/heads/main".to_string(), COMMIT_A),
        (String::new(), COMMIT_A),
    ];
    for (referencia, commit) in casos {
        let e = decision(almacen.ejecutar(
            Comando::RegistrarCheckpoint {
                turno,
                numero: 1,
                referencia: referencia.clone(),
                commit: commit.into(),
            },
            T1,
        ));
        assert!(
            matches!(e, ErrorDecision::CheckpointInvalido { .. }),
            "{referencia:?} {commit:?}: {e:?}"
        );
    }
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(almacen.checkpoint_de_turno(turno).unwrap(), None);
}

#[test]
fn checkpoint_con_referencia_ajena_o_traversal_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let turno = TurnoId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: turno, hilo }, T1)
        .unwrap();
    let antes = almacen.eventos_desde(0).unwrap().len();
    let casos = [
        (referencia(HiloId::nuevo(), 1), 1),
        (referencia(hilo, 2), 1),
        (format!("refs/aether/checkpoints/{hilo}/../1"), 1),
        (format!("refs/aether/checkpoints/../{hilo}/1"), 1),
    ];
    for (referencia, numero) in casos {
        let e = decision(almacen.ejecutar(
            Comando::RegistrarCheckpoint {
                turno,
                numero,
                referencia: referencia.clone(),
                commit: COMMIT_A.into(),
            },
            T1,
        ));
        assert!(
            matches!(
                e,
                ErrorDecision::CheckpointInvalido {
                    campo: "referencia"
                }
            ),
            "{referencia:?}: {e:?}"
        );
    }
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(almacen.checkpoint_de_turno(turno).unwrap(), None);
}

#[test]
fn checkpoint_de_turno_inexistente_o_terminado_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);

    let e = decision(almacen.ejecutar(registrar(hilo, TurnoId::nuevo(), 1, COMMIT_A), T1));
    assert!(matches!(e, ErrorDecision::TurnoNoExiste(_)), "{e:?}");

    let turno = TurnoId::nuevo();
    almacen
        .ejecutar(Comando::IniciarTurno { id: turno, hilo }, T1)
        .unwrap();
    terminar(&mut almacen, turno);
    let e = decision(almacen.ejecutar(registrar(hilo, turno, 1, COMMIT_A), T1));
    assert_eq!(e, ErrorDecision::TurnoYaTerminado(turno));
    assert_eq!(almacen.checkpoint_de_turno(turno).unwrap(), None);
}

#[test]
fn segundo_checkpoint_del_mismo_turno_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let turno = iniciar_turno_con_checkpoint(&mut almacen, hilo, 1, COMMIT_A);
    let antes = almacen.eventos_desde(0).unwrap().len();
    let e = decision(almacen.ejecutar(registrar(hilo, turno, 2, COMMIT_B), T1));
    assert_eq!(e, ErrorDecision::CheckpointYaRegistrado(turno));
    assert_eq!(almacen.eventos_desde(0).unwrap().len(), antes);
    assert_eq!(
        almacen.checkpoint_de_turno(turno).unwrap().unwrap().commit,
        COMMIT_A
    );
}

// ---------- orquestador puro y serializacion ----------

#[test]
fn decidir_produce_los_eventos_nuevos_con_su_tipo_serializado() {
    let mut estado = Estado::default();
    let proyecto = ProyectoId::nuevo();
    let hilo = HiloId::nuevo();
    let turno = TurnoId::nuevo();
    for c in [
        Comando::CrearProyecto {
            id: proyecto,
            nombre: "demo".into(),
            ruta: "/datos/proyectos/demo".into(),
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
    let wt = decidir(&estado, &asignar(hilo), T1).unwrap();
    assert_eq!(
        wt,
        vec![Evento::WorktreeAsignado {
            worktree: WorktreeHilo {
                hilo,
                ruta: RUTA_WT.into(),
                rama: RAMA_WT.into(),
            },
        }]
    );
    let cp = decidir(&estado, &registrar(hilo, turno, 1, COMMIT_A), T1).unwrap();
    assert_eq!(
        cp,
        vec![Evento::CheckpointRegistrado {
            checkpoint: CheckpointTurno {
                turno,
                hilo,
                numero: 1,
                referencia: referencia(hilo, 1),
                commit: COMMIT_A.into(),
            },
        }]
    );
    for evento in wt.iter().chain(cp.iter()) {
        let json = serde_json::to_value(evento).unwrap();
        assert_eq!(json["tipo"], evento.tipo());
        let vuelta: Evento = serde_json::from_value(json).unwrap();
        assert_eq!(&vuelta, evento);
    }
}

// ---------- unicidad, orden y validacion en la proyeccion ----------

#[test]
fn referencia_de_checkpoint_no_se_reutiliza_en_el_mismo_hilo() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let primero = iniciar_turno_con_checkpoint(&mut almacen, hilo, 1, COMMIT_A);
    terminar(&mut almacen, primero);
    let nuevo = TurnoId::nuevo();
    let r = almacen.ejecutar_varios(
        &[
            Comando::IniciarTurno { id: nuevo, hilo },
            registrar(hilo, nuevo, 1, COMMIT_B),
        ],
        T1,
    );
    assert!(r.is_err(), "{r:?}");
    assert_eq!(almacen.checkpoints_de_hilo(hilo).unwrap().len(), 1);
    assert_eq!(almacen.turnos_de_hilo(hilo).unwrap().len(), 1);

    // El mismo numero sigue siendo valido en otro hilo.
    let otro = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: otro,
                proyecto,
                titulo: "Otro".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    iniciar_turno_con_checkpoint(&mut almacen, otro, 1, COMMIT_B);
}

#[test]
fn checkpoints_salen_en_el_orden_de_creacion_de_los_turnos() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let mut crear = |numero: u32, inicio: Instante, commit: &str| {
        let turno = TurnoId::nuevo();
        almacen
            .ejecutar_varios(
                &[
                    Comando::IniciarTurno { id: turno, hilo },
                    registrar(hilo, turno, numero, commit),
                ],
                inicio,
            )
            .unwrap();
        almacen
            .ejecutar(Comando::TerminarTurno { turno, exito: true }, inicio)
            .unwrap();
        turno
    };
    let primero = crear(1, Instante(20), COMMIT_A);
    let segundo = crear(2, Instante(10), COMMIT_B);
    let orden: Vec<_> = almacen
        .checkpoints_de_hilo(hilo)
        .unwrap()
        .iter()
        .map(|c| c.turno)
        .collect();
    assert_eq!(orden, vec![primero, segundo]);
}

fn worktree_evento(hilo: HiloId, ruta: &str, rama: &str) -> Evento {
    Evento::WorktreeAsignado {
        worktree: WorktreeHilo {
            hilo,
            ruta: ruta.into(),
            rama: rama.into(),
        },
    }
}

#[test]
fn commit_directo_no_reserva_dos_veces_la_misma_ruta() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let otro = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: otro,
                proyecto,
                titulo: "Otro".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    almacen
        .commit(vec![worktree_evento(hilo, RUTA_WT, "aether/a")], T1)
        .unwrap();
    let con_barra = format!("{RUTA_WT}/");
    let r = almacen.commit(vec![worktree_evento(otro, &con_barra, "aether/b")], T1);
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert_eq!(almacen.worktree_de_hilo(otro).unwrap(), None);
    almacen
        .commit(vec![worktree_evento(otro, RUTA_OTRA, "aether/b")], T1)
        .unwrap();
}

#[test]
fn commit_directo_rechaza_worktree_con_campos_invalidos() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    for (ruta, rama) in [
        ("relativa/wt", "aether/a"),
        (RUTA_WT, "HEAD"),
        (RUTA_WT, "+x"),
    ] {
        let r = almacen.commit(vec![worktree_evento(hilo, ruta, rama)], T1);
        assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    }
    assert_eq!(almacen.worktree_de_hilo(hilo).unwrap(), None);
}

#[test]
fn rutas_con_separadores_repetidos_son_la_misma() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (proyecto, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let otro = HiloId::nuevo();
    almacen
        .ejecutar(
            Comando::CrearHilo {
                id: otro,
                proyecto,
                titulo: "Otro".into(),
                proveedor: "claude".into(),
            },
            T0,
        )
        .unwrap();
    almacen.ejecutar(asignar(hilo), T1).unwrap();
    let e = decision(almacen.ejecutar(
        Comando::AsignarWorktree {
            hilo: otro,
            ruta: RUTA_WT.replace("datos", "datos/"),
            rama: "aether/b".into(),
        },
        T1,
    ));
    assert!(matches!(e, ErrorDecision::WorktreeRutaEnUso(_)), "{e:?}");
}

#[test]
fn rama_con_mas_inicial_se_rechaza() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let e = decision(almacen.ejecutar(
        Comando::AsignarWorktree {
            hilo,
            ruta: RUTA_WT.into(),
            rama: "+topic".into(),
        },
        T1,
    ));
    assert!(
        matches!(e, ErrorDecision::WorktreeInvalido { campo: "rama" }),
        "{e:?}"
    );
}

fn turno_directo(hilo: HiloId, id: TurnoId, estado: EstadoTurno) -> Evento {
    Evento::TurnoIniciado {
        turno: Turno {
            id,
            hilo,
            estado,
            inicio: T1,
            fin: None,
        },
    }
}

#[test]
fn commit_directo_rechaza_referencia_de_checkpoint_distinta_de_la_exacta() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let turno = TurnoId::nuevo();
    let r = almacen.commit(
        vec![
            turno_directo(hilo, turno, EstadoTurno::Corriendo),
            Evento::CheckpointRegistrado {
                checkpoint: CheckpointTurno {
                    turno,
                    hilo,
                    numero: 1,
                    referencia: "refs/heads/main".into(),
                    commit: COMMIT_A.into(),
                },
            },
        ],
        T1,
    );
    assert!(matches!(r, Err(ErrorAlmacen::Inconsistente(_))), "{r:?}");
    assert!(almacen.turnos_de_hilo(hilo).unwrap().is_empty());
}

#[test]
fn checkpoint_de_turno_pendiente_se_rechaza_en_la_decision() {
    let mut almacen = Almacen::en_memoria().unwrap();
    let (_, hilo) = crear_proyecto_y_hilo(&mut almacen);
    let turno = TurnoId::nuevo();
    almacen
        .commit(vec![turno_directo(hilo, turno, EstadoTurno::Pendiente)], T1)
        .unwrap();
    let e = decision(almacen.ejecutar(registrar(hilo, turno, 1, COMMIT_A), T1));
    assert!(matches!(e, ErrorDecision::TurnoNoCorriendo(_)), "{e:?}");
}

//! Almacen SQLite: log de eventos + proyecciones en una sola transaccion.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{
    Receiver, RecvError, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel,
};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior, params};

use crate::dominio::{
    Aprobacion, CheckpointTurno, EstadoAprobacion, EstadoCuota, EstadoHilo, EstadoTurno, Hilo,
    Instante, Mensaje, Proyecto, Rol, Turno, WorktreeHilo,
};
use crate::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};
pub use crate::orquestador::TamanoEstado;
use crate::orquestador::{
    Comando, ErrorDecision, Estado, Evento, HistoricoDecision, aplicar, clave_ruta,
    decidir_con_historico, normalizar_proveedor, rama_valida, referencia_esperada,
    ruta_worktree_valida,
};

const VERSION_ESQUEMA: i64 = 5;

/// Espera maxima por un lock de escritura ajeno al abrir/migrar.
const ESPERA_BLOQUEO: std::time::Duration = std::time::Duration::from_secs(5);

/// Capacidad de la cola de cada suscriptor; si se llena, el suscriptor se desconecta.
pub const CAPACIDAD_SUSCRIPTOR: usize = 1024;

/// Maximo de mensajes devueltos por una pagina del historial.
pub const MAX_PAGINA_MENSAJES: usize = 200;

/// Maximo en bytes de una salida de herramienta incluida directamente en una pagina.
pub const MAX_RESUMEN_HERRAMIENTA: usize = 512;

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
-- Respaldo: a lo mucho un turno en ejecucion (corriendo o esperando_aprobacion) por hilo.
CREATE UNIQUE INDEX idx_turnos_hilo_activo ON turnos(hilo)
    WHERE estado IN ('corriendo', 'esperando_aprobacion');
CREATE INDEX idx_mensajes_hilo ON mensajes(hilo);
CREATE INDEX idx_aprobaciones_turno ON aprobaciones(turno);
";

/// v2: ultima lectura de cuota por proveedor de agentes.
const ESQUEMA_V2: &str = "
CREATE TABLE cuotas (
    proveedor TEXT PRIMARY KEY,
    usado_pct INTEGER CHECK (usado_pct IS NULL OR (usado_pct >= 0 AND usado_pct <= 100)),
    ventana TEXT,
    reinicio INTEGER,
    agotada INTEGER NOT NULL CHECK (agotada IN (0, 1)),
    costo_usd REAL CHECK (costo_usd IS NULL OR costo_usd >= 0.0),
    actualizado INTEGER NOT NULL
);
";

const COLUMNAS_CUOTA: &str =
    "proveedor, usado_pct, ventana, reinicio, agotada, costo_usd, actualizado";

/// v3: sesion del CLI por hilo y ajustes por proyecto. No son hechos de
/// dominio: no pasan por el log de eventos.
const ESQUEMA_V3: &str = "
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
);
";

/// Clave del ajuste de proyecto con el proveedor preferido.
pub const AJUSTE_PROVEEDOR: &str = "proveedor";
/// Clave del ajuste de proyecto con el modelo preferido.
pub const AJUSTE_MODELO: &str = "modelo";
/// Clave del ajuste de proyecto con el modo de permisos preferido.
pub const AJUSTE_MODO_PERMISOS: &str = "modo_permisos";

/// Longitud maxima en bytes del tipo de sesion guardado.
const MAX_TIPO_SESION: usize = 32;
/// Longitud maxima en bytes del identificador de sesion guardado.
const MAX_SESSION_ID: usize = 128;
/// Longitud maxima en bytes de la clave de un ajuste.
const MAX_CLAVE_AJUSTE: usize = 64;
/// Longitud maxima en bytes del valor de un ajuste.
const MAX_VALOR_AJUSTE: usize = 4096;

/// Estados terminales de un turno, como lista SQL para `NOT IN (...)`.
/// Compartida entre el indice parcial de v5 y las consultas para que el
/// planificador de SQLite use el indice.
macro_rules! terminales_sql {
    () => {
        "('completado', 'fallido', 'cancelado', 'interrumpido')"
    };
}

/// v4: worktree propio de cada hilo y checkpoint tomado antes de cada turno.
const ESQUEMA_V4: &str = "
CREATE TABLE worktrees_hilo (
    hilo TEXT PRIMARY KEY REFERENCES hilos(id),
    ruta TEXT NOT NULL,
    rama TEXT NOT NULL UNIQUE,
    UNIQUE (ruta)
);
CREATE TABLE checkpoints_turno (
    turno TEXT PRIMARY KEY REFERENCES turnos(id),
    hilo TEXT NOT NULL REFERENCES hilos(id),
    numero INTEGER NOT NULL,
    referencia TEXT NOT NULL,
    hash_commit TEXT NOT NULL
);
CREATE INDEX idx_checkpoints_turno_hilo ON checkpoints_turno(hilo);
CREATE UNIQUE INDEX idx_checkpoints_turno_referencia ON checkpoints_turno(hilo, numero);
";

/// v5: tabla aparte para el cuerpo de salidas grandes de herramientas, indices
/// parciales para turnos activos y aprobaciones pendientes, y limpieza del
/// indice redundante en checkpoints.
const ESQUEMA_V5: &str = concat!(
    "DROP INDEX IF EXISTS idx_checkpoints_turno_hilo;
CREATE INDEX idx_turnos_no_terminales ON turnos(hilo)
    WHERE estado NOT IN ",
    terminales_sql!(),
    ";
CREATE INDEX idx_aprobaciones_pendientes ON aprobaciones(turno)
    WHERE estado = 'pendiente';
CREATE TABLE salidas_herramienta (
    mensaje TEXT PRIMARY KEY REFERENCES mensajes(id),
    bytes INTEGER NOT NULL,
    contenido TEXT NOT NULL
);
"
);

const SQL_HILOS_DE_PROYECTO: &str = "SELECT id, proyecto, titulo, proveedor, estado FROM hilos
 WHERE proyecto = ?1 ORDER BY rowid";

const SQL_MENSAJES_DE_HILO: &str =
    "SELECT m.id, m.hilo, m.turno, m.rol, COALESCE(s.contenido, m.contenido), m.creado
 FROM mensajes m
 LEFT JOIN salidas_herramienta s ON s.mensaje = m.id
 WHERE m.hilo = ?1 ORDER BY m.rowid";

const SQL_PAGINA_MENSAJES: &str =
    "SELECT m.rowid, m.id, m.hilo, m.turno, m.rol, m.contenido, m.creado, s.bytes
 FROM mensajes m
 LEFT JOIN salidas_herramienta s ON s.mensaje = m.id
 WHERE m.hilo = ?1 ORDER BY m.rowid DESC LIMIT ?2";

const SQL_PAGINA_MENSAJES_ANTES_DE: &str =
    "SELECT m.rowid, m.id, m.hilo, m.turno, m.rol, m.contenido, m.creado, s.bytes
 FROM mensajes m
 LEFT JOIN salidas_herramienta s ON s.mensaje = m.id
 WHERE m.hilo = ?1 AND m.rowid < ?2 ORDER BY m.rowid DESC LIMIT ?3";

const SQL_CONTENIDO_MENSAJE: &str = "SELECT COALESCE(s.contenido, m.contenido)
 FROM mensajes m
 LEFT JOIN salidas_herramienta s ON s.mensaje = m.id
 WHERE m.id = ?1";

const SQL_TURNOS_DE_HILO: &str = "SELECT id, hilo, estado, inicio, fin FROM turnos
 WHERE hilo = ?1 ORDER BY rowid";

const SQL_TURNO_ACTIVO: &str = concat!(
    "SELECT id, hilo, estado, inicio, fin FROM turnos
 WHERE hilo = ?1 AND estado NOT IN ",
    terminales_sql!(),
    " ORDER BY rowid LIMIT 1"
);

const SQL_APROBACIONES_DE_TURNO: &str = "SELECT id, turno, descripcion, estado FROM aprobaciones
 WHERE turno = ?1 ORDER BY rowid";

const SQL_WORKTREE_DE_HILO: &str = "SELECT hilo, ruta, rama FROM worktrees_hilo WHERE hilo = ?1";

const SQL_CHECKPOINT_DE_TURNO: &str =
    "SELECT turno, hilo, numero, referencia, hash_commit FROM checkpoints_turno
 WHERE turno = ?1";

const SQL_CHECKPOINTS_DE_HILO: &str =
    "SELECT c.turno, c.hilo, c.numero, c.referencia, c.hash_commit
 FROM checkpoints_turno c JOIN turnos t ON t.id = c.turno
 WHERE c.hilo = ?1 ORDER BY t.rowid";

const SQL_SESION_DE_HILO: &str = "SELECT tipo, session_id FROM sesiones_hilo WHERE hilo = ?1";

const SQL_CARGAR_TURNOS_ACTIVOS: &str = concat!(
    "SELECT id, hilo, estado, inicio, fin FROM turnos
 WHERE estado NOT IN ",
    terminales_sql!()
);

const SQL_CARGAR_APROBACIONES_PENDIENTES: &str =
    "SELECT id, turno, descripcion, estado FROM aprobaciones WHERE estado = 'pendiente'";

const SQL_CARGAR_CHECKPOINTS_ACTIVOS: &str = concat!(
    "SELECT c.turno FROM checkpoints_turno c JOIN turnos t ON t.id = c.turno
 WHERE t.estado NOT IN ",
    terminales_sql!()
);

const SQL_HISTORICO_TURNO: &str = "SELECT estado FROM turnos WHERE id = ?1";

const SQL_HISTORICO_APROBACION: &str = "SELECT estado FROM aprobaciones WHERE id = ?1";

const SQL_HILO_DE_TURNO: &str = "SELECT hilo FROM turnos WHERE id = ?1";

const SQL_TURNOS_ACTIVOS_DE_HILO: &str =
    "SELECT COUNT(*) FROM turnos WHERE hilo = ?1 AND estado IN (?2, ?3)";

/// Errores del almacen.
#[derive(Debug, thiserror::Error)]
pub enum ErrorAlmacen {
    #[error("comando rechazado: {0}")]
    Decision(#[from] ErrorDecision),
    #[error("error de SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("error de JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("dato invalido en la base de datos: {0}")]
    DatoInvalido(String),
    #[error("proyeccion inconsistente: {0}")]
    Inconsistente(String),
}

/// Sesion del CLI asociada a un hilo para poder reanudarla.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SesionGuardada {
    /// Tipo de proveedor que emitio la sesion (`"claude"`, `"acp"`, ...).
    pub tipo: String,
    pub session_id: String,
}

/// Cursor opaco para pedir mensajes mas antiguos de un hilo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorMensajes(i64);

/// Mensaje dentro de una pagina del historial. Si `completo` es `false`,
/// `mensaje.contenido` trae solo el resumen y el cuerpo completo se lee bajo
/// demanda con `Almacen::contenido_mensaje`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MensajeHistorial {
    pub mensaje: Mensaje,
    pub completo: bool,
    pub bytes_contenido: u64,
}

/// Pagina del historial de mensajes en orden cronologico ascendente.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaginaMensajes {
    pub mensajes: Vec<MensajeHistorial>,
    pub anteriores: Option<CursorMensajes>,
}

/// Resultado de `EXPLAIN QUERY PLAN` para una consulta del almacen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanConsulta {
    pub nombre: &'static str,
    pub detalle: Vec<String>,
}

/// Evento ya persistido, con su posicion en el log.
#[derive(Clone, Debug, PartialEq)]
pub struct EventoConfirmado {
    pub seq: i64,
    pub creado: Instante,
    pub evento: Evento,
}

pub struct Almacen {
    conn: Connection,
    estado: Estado,
    /// `PRAGMA data_version` visto al cargar el estado o al ultimo commit propio.
    data_version: i64,
    suscriptores: Vec<Suscriptor>,
}

/// Lado emisor de una suscripcion.
struct Suscriptor {
    emisor: SyncSender<EventoConfirmado>,
    atrasado: Arc<AtomicBool>,
}

/// Lado receptor de una suscripcion a los eventos confirmados.
///
/// Si el consumidor se atrasa y su cola se llena, el almacen lo desconecta (sin
/// bloquear el commit) y marca `atrasada()`. Tras recibir `Disconnected` con
/// `atrasada() == true`, el consumidor primero vuelve a suscribirse y despues
/// rellena el hueco con `Almacen::eventos_desde(ultimo_seq)`, descartando por
/// `seq` los eventos repetidos; en ese orden no se pierde ninguno aunque otra
/// conexion escriba en medio. Un `Disconnected` con `atrasada() == false` es un
/// cierre normal del almacen.
///
/// Solo se notifican los commits de este almacen; los de otras conexiones se
/// leen con `eventos_desde`.
#[derive(Debug)]
pub struct Suscripcion {
    receptor: Receiver<EventoConfirmado>,
    atrasado: Arc<AtomicBool>,
}

impl Suscripcion {
    pub fn recv(&self) -> Result<EventoConfirmado, RecvError> {
        self.receptor.recv()
    }

    pub fn try_recv(&self) -> Result<EventoConfirmado, TryRecvError> {
        self.receptor.try_recv()
    }

    pub fn recv_timeout(&self, espera: Duration) -> Result<EventoConfirmado, RecvTimeoutError> {
        self.receptor.recv_timeout(espera)
    }

    /// `true` si el almacen desconecto esta suscripcion porque su cola se lleno.
    pub fn atrasada(&self) -> bool {
        self.atrasado.load(Ordering::Acquire)
    }
}

impl Almacen {
    /// Abre (o crea) la base en `ruta` con WAL y llaves foraneas.
    ///
    /// En Unix el archivo se crea (o se ajusta) con modo 0600. Los archivos
    /// `-wal` y `-shm` heredan el modo del principal, pero quien puede crear o
    /// borrar entradas lo decide el directorio: el directorio padre debe ser
    /// privado (p. ej. 0700). En Windows la proteccion depende de las ACL del
    /// perfil del usuario; aqui no se modifica nada.
    pub fn abrir(ruta: impl AsRef<Path>) -> Result<Self, ErrorAlmacen> {
        let ruta = ruta.as_ref();
        #[cfg(unix)]
        restringir_permisos(ruta)?;
        let conn = Connection::open(ruta)?;
        conn.busy_timeout(ESPERA_BLOQUEO)?;
        let modo: String = conn.query_row("PRAGMA journal_mode = WAL", [], |f| f.get(0))?;
        if !modo.eq_ignore_ascii_case("wal") {
            return Err(ErrorAlmacen::DatoInvalido(format!(
                "no se pudo activar el modo WAL (modo actual: {modo})"
            )));
        }
        Self::iniciar(conn)
    }

    /// Base en memoria (pruebas).
    pub fn en_memoria() -> Result<Self, ErrorAlmacen> {
        Self::iniciar(Connection::open_in_memory()?)
    }

    fn iniciar(mut conn: Connection) -> Result<Self, ErrorAlmacen> {
        conn.pragma_update(None, "foreign_keys", true)?;
        migrar(&mut conn)?;
        // Una sola transaccion de lectura: version y estado salen del mismo snapshot.
        let (data_version, estado) = {
            let tx = conn.transaction()?;
            let version = leer_data_version(&tx)?;
            let estado = cargar_estado(&tx)?;
            tx.finish()?;
            (version, estado)
        };
        Ok(Self {
            conn,
            estado,
            data_version,
            suscriptores: Vec::new(),
        })
    }

    /// Instantanea local del estado: se refresca en cada commit exitoso de
    /// este almacen. Las escrituras de otras conexiones se ven tras
    /// `refrescar()` o tras el siguiente commit propio exitoso; si un comando
    /// se rechaza, el estado no cambia y hay que llamar a `refrescar()`.
    pub fn estado(&self) -> &Estado {
        &self.estado
    }

    /// Contadores de entidades retenidas en el estado en memoria.
    pub fn tamano_estado(&self) -> TamanoEstado {
        self.estado.tamano()
    }

    /// Recarga el estado si otra conexion escribio desde la ultima lectura.
    /// Devuelve `true` si hubo recarga. No notifica a los suscriptores: los
    /// eventos ajenos se leen con `eventos_desde`.
    pub fn refrescar(&mut self) -> Result<bool, ErrorAlmacen> {
        let tx = self.conn.transaction()?;
        let version = leer_data_version(&tx)?;
        if version == self.data_version {
            tx.finish()?;
            return Ok(false);
        }
        let estado = cargar_estado(&tx)?;
        tx.finish()?;
        self.estado = estado;
        self.data_version = version;
        Ok(true)
    }

    /// Escribe eventos y proyecciones en una transaccion; luego actualiza el estado y notifica.
    pub fn commit(
        &mut self,
        eventos: Vec<Evento>,
        ahora: Instante,
    ) -> Result<Vec<EventoConfirmado>, ErrorAlmacen> {
        let mut eventos = Some(eventos);
        self.escribir(1, |_, _, _| Ok(eventos.take().unwrap_or_default()), ahora)
    }

    /// `decidir` + `commit`, ambos dentro de la misma transaccion de escritura.
    pub fn ejecutar(
        &mut self,
        comando: Comando,
        ahora: Instante,
    ) -> Result<Vec<EventoConfirmado>, ErrorAlmacen> {
        self.ejecutar_varios(std::slice::from_ref(&comando), ahora)
    }

    /// Ejecuta `comandos` en orden dentro de una sola transaccion de escritura.
    ///
    /// Cada comando se decide sobre el estado que dejan los anteriores. Si
    /// alguno se rechaza o falla la escritura, no se persiste ninguno.
    pub fn ejecutar_varios(
        &mut self,
        comandos: &[Comando],
        ahora: Instante,
    ) -> Result<Vec<EventoConfirmado>, ErrorAlmacen> {
        self.escribir(
            comandos.len(),
            |i, tx, estado| {
                let comando = &comandos[i];
                let historico = historico_de(tx, estado, comando)?;
                Ok(decidir_con_historico(estado, &historico, comando, ahora)?)
            },
            ahora,
        )
    }

    /// Toma el lock de escritura, refresca el estado si otra conexion escribio,
    /// obtiene los eventos de cada uno de los `pasos` y los persiste con sus
    /// proyecciones. Cada paso ve el estado y las proyecciones de los anteriores.
    fn escribir(
        &mut self,
        pasos: usize,
        mut eventos: impl FnMut(usize, &Transaction<'_>, &Estado) -> Result<Vec<Evento>, ErrorAlmacen>,
        ahora: Instante,
    ) -> Result<Vec<EventoConfirmado>, ErrorAlmacen> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = leer_data_version(&tx)?;
        // La recarga vive en un estado local hasta que el commit tiene exito.
        let mut recargado = if version != self.data_version {
            Some(cargar_estado(&tx)?)
        } else {
            None
        };
        // Estado intermedio entre pasos: solo se materializa si hay mas de uno.
        let mut intermedio: Option<Estado> = None;
        let mut confirmados = Vec::new();
        for paso in 0..pasos {
            let base = recargado.as_ref().unwrap_or(&self.estado);
            let nuevos = eventos(paso, &tx, intermedio.as_ref().unwrap_or(base))?;
            if paso + 1 < pasos {
                let estado = intermedio.get_or_insert_with(|| base.clone());
                for evento in &nuevos {
                    aplicar(estado, evento);
                }
            }
            for evento in nuevos {
                let json = serde_json::to_string(&evento)?;
                tx.execute(
                    "INSERT INTO eventos (tipo, json, creado) VALUES (?1, ?2, ?3)",
                    params![evento.tipo(), json, ahora.0],
                )?;
                let seq = tx.last_insert_rowid();
                proyectar(&tx, &evento)?;
                confirmados.push(EventoConfirmado {
                    seq,
                    creado: ahora,
                    evento,
                });
            }
        }
        tx.commit()?;
        if let Some(estado) = recargado.take() {
            self.estado = estado;
            self.data_version = version;
        }
        for confirmado in &confirmados {
            aplicar(&mut self.estado, &confirmado.evento);
        }
        for confirmado in &confirmados {
            // Nunca bloquea: si la cola esta llena se marca el atraso y se descarta
            // al suscriptor; si el receptor se fue, se descarta sin marca.
            self.suscriptores
                .retain(|s| match s.emisor.try_send(confirmado.clone()) {
                    Ok(()) => true,
                    Err(TrySendError::Full(_)) => {
                        s.atrasado.store(true, Ordering::Release);
                        false
                    }
                    Err(TrySendError::Disconnected(_)) => false,
                });
        }
        Ok(confirmados)
    }

    /// Suscripcion en memoria a los eventos confirmados.
    ///
    /// La cola es acotada (`CAPACIDAD_SUSCRIPTOR`): un suscriptor que se atrasa
    /// queda desconectado y `Suscripcion::atrasada()` lo distingue de un cierre
    /// normal; debe volver a suscribirse primero, luego ponerse al dia con
    /// `eventos_desde(ultimo_seq)` y descartar los `seq` repetidos.
    pub fn suscribir(&mut self) -> Suscripcion {
        let (emisor, receptor) = sync_channel(CAPACIDAD_SUSCRIPTOR);
        let atrasado = Arc::new(AtomicBool::new(false));
        self.suscriptores.push(Suscriptor {
            emisor,
            atrasado: Arc::clone(&atrasado),
        });
        Suscripcion { receptor, atrasado }
    }

    /// Eventos con `seq` mayor al indicado, en orden.
    pub fn eventos_desde(&self, seq: i64) -> Result<Vec<EventoConfirmado>, ErrorAlmacen> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq, creado, json FROM eventos WHERE seq > ?1 ORDER BY seq")?;
        let filas = stmt
            .query_map(params![seq], |f| {
                Ok((
                    f.get::<_, i64>(0)?,
                    f.get::<_, i64>(1)?,
                    f.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        filas
            .into_iter()
            .map(|(seq, creado, json)| {
                Ok(EventoConfirmado {
                    seq,
                    creado: Instante(creado),
                    evento: serde_json::from_str(&json)?,
                })
            })
            .collect()
    }

    pub fn listar_proyectos(&self) -> Result<Vec<Proyecto>, ErrorAlmacen> {
        leer_proyectos(&self.conn)
    }

    pub fn hilos_de_proyecto(&self, proyecto: ProyectoId) -> Result<Vec<Hilo>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(SQL_HILOS_DE_PROYECTO)?;
        let filas = stmt
            .query_map(params![proyecto.to_string()], fila_hilo)?
            .collect::<Result<Vec<_>, _>>()?;
        filas.into_iter().map(hilo_desde_fila).collect()
    }

    pub fn mensajes_de_hilo(&self, hilo: HiloId) -> Result<Vec<Mensaje>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(SQL_MENSAJES_DE_HILO)?;
        let filas = stmt
            .query_map(params![hilo.to_string()], |f| {
                Ok((
                    f.get::<_, String>(0)?,
                    f.get::<_, String>(1)?,
                    f.get::<_, Option<String>>(2)?,
                    f.get::<_, String>(3)?,
                    f.get::<_, String>(4)?,
                    f.get::<_, i64>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        filas
            .into_iter()
            .map(|(id, hilo, turno, rol, contenido, creado)| {
                Ok(Mensaje {
                    id: parsear(&id)?,
                    hilo: parsear(&hilo)?,
                    turno: turno.as_deref().map(parsear).transpose()?,
                    rol: Rol::desde_texto(&rol)
                        .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("rol {rol}")))?,
                    contenido,
                    creado: Instante(creado),
                })
            })
            .collect()
    }

    /// Pagina de mensajes del hilo en orden cronologico ascendente.
    ///
    /// Con `antes_de = None` devuelve los `limite` mensajes mas recientes.
    /// Pasar `PaginaMensajes::anteriores` carga la pagina inmediatamente
    /// anterior por cursor (sin `OFFSET`). `limite` se acota a
    /// `1..=MAX_PAGINA_MENSAJES`. Las salidas de herramientas que superan
    /// `MAX_RESUMEN_HERRAMIENTA` bytes llegan resumidas (`completo = false`) y
    /// su cuerpo completo se lee bajo demanda con `contenido_mensaje`.
    pub fn pagina_mensajes(
        &self,
        hilo: HiloId,
        antes_de: Option<CursorMensajes>,
        limite: usize,
    ) -> Result<PaginaMensajes, ErrorAlmacen> {
        let limite = limite.clamp(1, MAX_PAGINA_MENSAJES);
        let pedir = (limite + 1) as i64;
        let hilo_texto = hilo.to_string();
        let mut filas = match antes_de {
            None => {
                let mut stmt = self.conn.prepare(SQL_PAGINA_MENSAJES)?;
                stmt.query_map(params![hilo_texto, pedir], fila_pagina_mensaje)?
                    .collect::<Result<Vec<_>, _>>()?
            }
            Some(CursorMensajes(rowid)) => {
                let mut stmt = self.conn.prepare(SQL_PAGINA_MENSAJES_ANTES_DE)?;
                stmt.query_map(params![hilo_texto, rowid, pedir], fila_pagina_mensaje)?
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        let hay_anteriores = filas.len() > limite;
        if hay_anteriores {
            filas.truncate(limite);
        }
        filas.reverse();
        let anteriores = if hay_anteriores {
            filas.first().map(|f| CursorMensajes(f.0))
        } else {
            None
        };
        let mensajes = filas
            .into_iter()
            .map(mensaje_historial_desde_fila)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PaginaMensajes {
            mensajes,
            anteriores,
        })
    }

    /// Contenido completo de cualquier mensaje, leido bajo demanda.
    pub fn contenido_mensaje(&self, id: MensajeId) -> Result<Option<String>, ErrorAlmacen> {
        Ok(self
            .conn
            .query_row(SQL_CONTENIDO_MENSAJE, params![id.to_string()], |f| f.get(0))
            .optional()?)
    }

    /// Planes de consulta (`EXPLAIN QUERY PLAN`) de las consultas por hilo,
    /// turno y mensaje.
    pub fn planes_de_consulta(&self) -> Result<Vec<PlanConsulta>, ErrorAlmacen> {
        let id = "0";
        let limite = 50_i64;
        let cursor = 100_i64;
        let corriendo = EstadoTurno::Corriendo.como_texto();
        let esperando = EstadoTurno::EsperandoAprobacion.como_texto();
        let consultas: &[(&'static str, &str, &[&dyn ToSql])] = &[
            ("hilos_de_proyecto", SQL_HILOS_DE_PROYECTO, &[&id]),
            ("mensajes_de_hilo", SQL_MENSAJES_DE_HILO, &[&id]),
            ("pagina_mensajes", SQL_PAGINA_MENSAJES, &[&id, &limite]),
            (
                "pagina_mensajes_antes_de",
                SQL_PAGINA_MENSAJES_ANTES_DE,
                &[&id, &cursor, &limite],
            ),
            ("contenido_mensaje", SQL_CONTENIDO_MENSAJE, &[&id]),
            ("turnos_de_hilo", SQL_TURNOS_DE_HILO, &[&id]),
            ("turno_activo", SQL_TURNO_ACTIVO, &[&id]),
            ("aprobaciones_de_turno", SQL_APROBACIONES_DE_TURNO, &[&id]),
            ("worktree_de_hilo", SQL_WORKTREE_DE_HILO, &[&id]),
            ("checkpoint_de_turno", SQL_CHECKPOINT_DE_TURNO, &[&id]),
            ("checkpoints_de_hilo", SQL_CHECKPOINTS_DE_HILO, &[&id]),
            ("sesion_de_hilo", SQL_SESION_DE_HILO, &[&id]),
            ("cargar_turnos_activos", SQL_CARGAR_TURNOS_ACTIVOS, &[]),
            (
                "cargar_aprobaciones_pendientes",
                SQL_CARGAR_APROBACIONES_PENDIENTES,
                &[],
            ),
            (
                "cargar_checkpoints_activos",
                SQL_CARGAR_CHECKPOINTS_ACTIVOS,
                &[],
            ),
            ("historico_turno", SQL_HISTORICO_TURNO, &[&id]),
            ("historico_aprobacion", SQL_HISTORICO_APROBACION, &[&id]),
            ("hilo_de_turno", SQL_HILO_DE_TURNO, &[&id]),
            (
                "turnos_activos_de_hilo",
                SQL_TURNOS_ACTIVOS_DE_HILO,
                &[&id, &corriendo, &esperando],
            ),
        ];
        consultas
            .iter()
            .map(|(nombre, sql, parametros)| explicar(&self.conn, nombre, sql, parametros))
            .collect()
    }

    /// Turno no terminal del hilo, leido de la tabla proyectada.
    pub fn turno_activo(&self, hilo: HiloId) -> Result<Option<Turno>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(SQL_TURNO_ACTIVO)?;
        let fila = stmt
            .query_map(params![hilo.to_string()], fila_turno)?
            .next()
            .transpose()?;
        fila.map(turno_desde_fila).transpose()
    }

    /// Todos los turnos de un hilo en orden de creacion, leidos desde SQLite.
    pub fn turnos_de_hilo(&self, hilo: HiloId) -> Result<Vec<Turno>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(SQL_TURNOS_DE_HILO)?;
        let filas = stmt
            .query_map(params![hilo.to_string()], fila_turno)?
            .collect::<Result<Vec<_>, _>>()?;
        filas.into_iter().map(turno_desde_fila).collect()
    }

    /// Todas las aprobaciones de un turno en orden de creacion, leidas desde SQLite.
    pub fn aprobaciones_de_turno(&self, turno: TurnoId) -> Result<Vec<Aprobacion>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(SQL_APROBACIONES_DE_TURNO)?;
        let filas = stmt
            .query_map(params![turno.to_string()], fila_aprobacion)?
            .collect::<Result<Vec<_>, _>>()?;
        filas.into_iter().map(aprobacion_desde_fila).collect()
    }

    /// Worktree asignado al hilo, si lo tiene.
    pub fn worktree_de_hilo(&self, hilo: HiloId) -> Result<Option<WorktreeHilo>, ErrorAlmacen> {
        let fila = self
            .conn
            .query_row(SQL_WORKTREE_DE_HILO, params![hilo.to_string()], |f| {
                Ok((
                    f.get::<_, String>(0)?,
                    f.get::<_, String>(1)?,
                    f.get::<_, String>(2)?,
                ))
            })
            .optional()?;
        fila.map(|(hilo, ruta, rama)| {
            Ok(WorktreeHilo {
                hilo: parsear(&hilo)?,
                ruta,
                rama,
            })
        })
        .transpose()
    }

    /// Checkpoint registrado para el turno, si lo hay.
    pub fn checkpoint_de_turno(
        &self,
        turno: TurnoId,
    ) -> Result<Option<CheckpointTurno>, ErrorAlmacen> {
        let fila = self
            .conn
            .query_row(
                SQL_CHECKPOINT_DE_TURNO,
                params![turno.to_string()],
                fila_checkpoint,
            )
            .optional()?;
        fila.map(checkpoint_desde_fila).transpose()
    }

    /// Checkpoints de un hilo en orden de creacion de su turno.
    pub fn checkpoints_de_hilo(&self, hilo: HiloId) -> Result<Vec<CheckpointTurno>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(SQL_CHECKPOINTS_DE_HILO)?;
        let filas = stmt
            .query_map(params![hilo.to_string()], fila_checkpoint)?
            .collect::<Result<Vec<_>, _>>()?;
        filas.into_iter().map(checkpoint_desde_fila).collect()
    }

    /// Cierra como `Interrumpido` todos los turnos que quedaron activos (por
    /// ejemplo tras un cierre inesperado de la app), rechaza sus aprobaciones
    /// pendientes y deja sus hilos inactivos, en una sola transaccion.
    ///
    /// Decide sobre el estado leido dentro de la transaccion de escritura, asi
    /// que tambien cierra los turnos abiertos por otras conexiones. Devuelve
    /// los turnos cerrados; sin turnos activos no escribe eventos.
    pub fn recuperar_turnos_colgados(
        &mut self,
        ahora: Instante,
    ) -> Result<Vec<TurnoId>, ErrorAlmacen> {
        let mut cerrados = Vec::new();
        self.escribir(
            1,
            |_, _, estado| {
                cerrados.clear();
                let mut eventos = Vec::new();
                // Cada turno solo toca sus propias aprobaciones: decidir todos
                // sobre el mismo estado da el mismo resultado que en serie.
                for turno in estado.turnos_activos() {
                    eventos.extend(decidir_con_historico(
                        estado,
                        &HistoricoDecision::default(),
                        &Comando::InterrumpirTurno { turno: turno.id },
                        ahora,
                    )?);
                    cerrados.push(turno.id);
                }
                Ok(eventos)
            },
            ahora,
        )?;
        Ok(cerrados)
    }

    /// Guarda (o sobrescribe) la sesion del CLI asociada a `hilo`.
    ///
    /// `tipo` admite 1..=32 bytes `[a-z0-9_]`; `session_id`, 1..=128 bytes
    /// `[A-Za-z0-9_-]` sin empezar por `-`. No agrega eventos al log.
    pub fn guardar_sesion_hilo(
        &mut self,
        hilo: HiloId,
        tipo: &str,
        session_id: &str,
        ahora: Instante,
    ) -> Result<(), ErrorAlmacen> {
        validar_tipo_sesion(tipo)?;
        validar_session_id(session_id)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        exigir_hilo(&tx, hilo)?;
        tx.execute(
            "INSERT INTO sesiones_hilo (hilo, tipo, session_id, actualizado)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (hilo) DO UPDATE SET
                 tipo = excluded.tipo,
                 session_id = excluded.session_id,
                 actualizado = excluded.actualizado",
            params![hilo.to_string(), tipo, session_id, ahora.0],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Sesion del CLI guardada para `hilo`, si la hay.
    pub fn sesion_de_hilo(&self, hilo: HiloId) -> Result<Option<SesionGuardada>, ErrorAlmacen> {
        Ok(self
            .conn
            .query_row(SQL_SESION_DE_HILO, params![hilo.to_string()], |f| {
                Ok(SesionGuardada {
                    tipo: f.get(0)?,
                    session_id: f.get(1)?,
                })
            })
            .optional()?)
    }

    /// Fija (o sobrescribe) un ajuste del proyecto.
    ///
    /// `clave` admite 1..=64 bytes `[a-z0-9_.]`; `valor`, 1..=4096 bytes sin
    /// `\0`. No agrega eventos al log.
    pub fn fijar_ajuste_proyecto(
        &mut self,
        proyecto: ProyectoId,
        clave: &str,
        valor: &str,
    ) -> Result<(), ErrorAlmacen> {
        validar_clave_ajuste(clave)?;
        validar_valor_ajuste(valor)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        exigir_proyecto(&tx, proyecto)?;
        tx.execute(
            "INSERT INTO ajustes_proyecto (proyecto, clave, valor) VALUES (?1, ?2, ?3)
             ON CONFLICT (proyecto, clave) DO UPDATE SET valor = excluded.valor",
            params![proyecto.to_string(), clave, valor],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Valor de un ajuste del proyecto, si esta fijado.
    pub fn ajuste_proyecto(
        &self,
        proyecto: ProyectoId,
        clave: &str,
    ) -> Result<Option<String>, ErrorAlmacen> {
        validar_clave_ajuste(clave)?;
        exigir_proyecto(&self.conn, proyecto)?;
        Ok(self
            .conn
            .query_row(
                "SELECT valor FROM ajustes_proyecto WHERE proyecto = ?1 AND clave = ?2",
                params![proyecto.to_string(), clave],
                |f| f.get(0),
            )
            .optional()?)
    }

    /// Borra un ajuste del proyecto; devuelve `true` si existia.
    pub fn borrar_ajuste_proyecto(
        &mut self,
        proyecto: ProyectoId,
        clave: &str,
    ) -> Result<bool, ErrorAlmacen> {
        validar_clave_ajuste(clave)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        exigir_proyecto(&tx, proyecto)?;
        let n = tx.execute(
            "DELETE FROM ajustes_proyecto WHERE proyecto = ?1 AND clave = ?2",
            params![proyecto.to_string(), clave],
        )?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// Todos los ajustes del proyecto, ordenados por clave.
    pub fn ajustes_de_proyecto(
        &self,
        proyecto: ProyectoId,
    ) -> Result<Vec<(String, String)>, ErrorAlmacen> {
        exigir_proyecto(&self.conn, proyecto)?;
        let mut stmt = self.conn.prepare(
            "SELECT clave, valor FROM ajustes_proyecto WHERE proyecto = ?1 ORDER BY clave",
        )?;
        let filas = stmt
            .query_map(params![proyecto.to_string()], |f| {
                Ok((f.get(0)?, f.get(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(filas)
    }

    /// Ultima lectura de cuota del proveedor, leida desde SQLite.
    pub fn cuota(&self, proveedor: &str) -> Result<Option<EstadoCuota>, ErrorAlmacen> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNAS_CUOTA} FROM cuotas WHERE proveedor = ?1"
        ))?;
        let fila = stmt
            .query_map(params![normalizar_proveedor(proveedor)], fila_cuota)?
            .next()
            .transpose()?;
        fila.map(cuota_desde_fila).transpose()
    }

    /// Ultimas lecturas de cuota de todos los proveedores, ordenadas por proveedor.
    pub fn listar_cuotas(&self) -> Result<Vec<EstadoCuota>, ErrorAlmacen> {
        leer_cuotas(&self.conn)
    }

    pub fn version_esquema(&self) -> Result<i64, ErrorAlmacen> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |f| f.get(0))?)
    }

    pub fn modo_diario(&self) -> Result<String, ErrorAlmacen> {
        Ok(self
            .conn
            .pragma_query_value(None, "journal_mode", |f| f.get(0))?)
    }
}

fn migrar(conn: &mut Connection) -> Result<(), ErrorAlmacen> {
    // Lectura normal: una BD ya migrada no toma el lock de escritura.
    let version: i64 = conn.pragma_query_value(None, "user_version", |f| f.get(0))?;
    if version > VERSION_ESQUEMA {
        return Err(version_nueva(version));
    }
    if version >= VERSION_ESQUEMA {
        return Ok(());
    }
    // IMMEDIATE: toma el lock de escritura y revalida la version dentro, para
    // que dos procesos no migren a la vez.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |f| f.get(0))?;
    if version > VERSION_ESQUEMA {
        return Err(version_nueva(version));
    }
    if version < 1 {
        tx.execute_batch(ESQUEMA_V1)?;
        tx.pragma_update(None, "user_version", 1)?;
    }
    if version < 2 {
        tx.execute_batch(ESQUEMA_V2)?;
        tx.pragma_update(None, "user_version", 2)?;
    }
    if version < 3 {
        tx.execute_batch(ESQUEMA_V3)?;
        tx.pragma_update(None, "user_version", 3)?;
    }
    if version < 4 {
        tx.execute_batch(ESQUEMA_V4)?;
        tx.pragma_update(None, "user_version", 4)?;
    }
    if version < 5 {
        tx.execute_batch(ESQUEMA_V5)?;
        migrar_salidas_a_v5(&tx)?;
        tx.pragma_update(None, "user_version", 5)?;
    }
    tx.commit()?;
    Ok(())
}

/// Filas leidas por lote durante la migracion de salidas grandes a v5.
const LOTE_MIGRACION_V5: i64 = 256;

/// Mueve a `salidas_herramienta` el cuerpo completo de las salidas grandes que
/// ya estaban en `mensajes` y deja solo el resumen en la tabla principal.
fn migrar_salidas_a_v5(tx: &Transaction<'_>) -> Result<(), ErrorAlmacen> {
    let limite = MAX_RESUMEN_HERRAMIENTA as i64;
    let mut seleccionar = tx.prepare(
        "SELECT rowid, id, contenido FROM mensajes
         WHERE rowid > ?1 AND rol = 'herramienta' AND length(CAST(contenido AS BLOB)) > ?2
         ORDER BY rowid LIMIT ?3",
    )?;
    let mut insertar = tx.prepare(
        "INSERT INTO salidas_herramienta (mensaje, bytes, contenido) VALUES (?1, ?2, ?3)",
    )?;
    let mut actualizar = tx.prepare("UPDATE mensajes SET contenido = ?1 WHERE id = ?2")?;
    let mut ultimo_rowid: i64 = 0;
    loop {
        let lote: Vec<(i64, String, String)> = seleccionar
            .query_map(params![ultimo_rowid, limite, LOTE_MIGRACION_V5], |f| {
                Ok((f.get(0)?, f.get(1)?, f.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if lote.is_empty() {
            break;
        }
        let procesadas = lote.len() as i64;
        for (rowid, id, contenido) in lote {
            ultimo_rowid = rowid;
            let resumen = resumir_herramienta(&contenido);
            let bytes = i64::try_from(contenido.len()).map_err(|_| {
                ErrorAlmacen::DatoInvalido(
                    "longitud de salida de herramienta fuera de rango".to_string(),
                )
            })?;
            insertar.execute(params![id, bytes, contenido])?;
            let n = actualizar.execute(params![resumen, id])?;
            una_fila(n, "resumen de salida de herramienta")?;
        }
        if procesadas < LOTE_MIGRACION_V5 {
            break;
        }
    }
    Ok(())
}

/// Prefijo UTF-8 valido de como maximo `MAX_RESUMEN_HERRAMIENTA` bytes.
fn resumir_herramienta(contenido: &str) -> &str {
    let mut fin = MAX_RESUMEN_HERRAMIENTA.min(contenido.len());
    while fin > 0 && !contenido.is_char_boundary(fin) {
        fin -= 1;
    }
    &contenido[..fin]
}

fn explicar(
    conn: &Connection,
    nombre: &'static str,
    sql: &str,
    parametros: &[&dyn ToSql],
) -> Result<PlanConsulta, ErrorAlmacen> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let detalle = stmt
        .query_map(parametros, |f| f.get::<_, String>(3))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PlanConsulta { nombre, detalle })
}

/// Error `HiloNoExiste` si el hilo no esta en la tabla proyectada.
fn exigir_hilo(conn: &Connection, hilo: HiloId) -> Result<(), ErrorAlmacen> {
    let existe = conn
        .query_row(
            "SELECT 1 FROM hilos WHERE id = ?1",
            params![hilo.to_string()],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if existe {
        Ok(())
    } else {
        Err(ErrorDecision::HiloNoExiste(hilo).into())
    }
}

/// Error `ProyectoNoExiste` si el proyecto no esta en la tabla proyectada.
fn exigir_proyecto(conn: &Connection, proyecto: ProyectoId) -> Result<(), ErrorAlmacen> {
    let existe = conn
        .query_row(
            "SELECT 1 FROM proyectos WHERE id = ?1",
            params![proyecto.to_string()],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if existe {
        Ok(())
    } else {
        Err(ErrorDecision::ProyectoNoExiste(proyecto).into())
    }
}

/// Exige 1..=`maximo` bytes, todos aceptados por `permitido`.
fn validar_texto(
    campo: &str,
    valor: &str,
    maximo: usize,
    permitido: impl Fn(u8) -> bool,
) -> Result<(), ErrorAlmacen> {
    if valor.is_empty() || valor.len() > maximo || !valor.bytes().all(permitido) {
        return Err(ErrorAlmacen::DatoInvalido(format!(
            "{campo}: se esperan 1..={maximo} bytes con caracteres permitidos"
        )));
    }
    Ok(())
}

fn validar_tipo_sesion(tipo: &str) -> Result<(), ErrorAlmacen> {
    validar_texto("tipo de sesion", tipo, MAX_TIPO_SESION, |b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
    })
}

/// Mismas reglas que `--resume` en la configuracion de Claude: el id acaba
/// como argumento de un proceso.
fn validar_session_id(id: &str) -> Result<(), ErrorAlmacen> {
    validar_texto("id de sesion", id, MAX_SESSION_ID, |b| {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    })?;
    if id.starts_with('-') {
        return Err(ErrorAlmacen::DatoInvalido(
            "id de sesion: no puede empezar por '-'".to_owned(),
        ));
    }
    Ok(())
}

fn validar_clave_ajuste(clave: &str) -> Result<(), ErrorAlmacen> {
    validar_texto("clave de ajuste", clave, MAX_CLAVE_AJUSTE, |b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.'
    })
}

fn validar_valor_ajuste(valor: &str) -> Result<(), ErrorAlmacen> {
    validar_texto("valor de ajuste", valor, MAX_VALOR_AJUSTE, |b| b != 0)
}

fn version_nueva(version: i64) -> ErrorAlmacen {
    ErrorAlmacen::DatoInvalido(format!(
        "esquema v{version} es mas nuevo que el soportado (v{VERSION_ESQUEMA})"
    ))
}

fn parsear<T: FromStr>(texto: &str) -> Result<T, ErrorAlmacen> {
    texto
        .parse()
        .map_err(|_| ErrorAlmacen::DatoInvalido(format!("id {texto}")))
}

type FilaHilo = (String, String, String, String, String);
type FilaTurno = (String, String, String, i64, Option<i64>);
type FilaAprobacion = (String, String, String, String);
type FilaCheckpoint = (String, String, i64, String, String);
type FilaPaginaMensaje = (
    i64,
    String,
    String,
    Option<String>,
    String,
    String,
    i64,
    Option<i64>,
);

fn fila_pagina_mensaje(f: &rusqlite::Row<'_>) -> rusqlite::Result<FilaPaginaMensaje> {
    Ok((
        f.get(0)?,
        f.get(1)?,
        f.get(2)?,
        f.get(3)?,
        f.get(4)?,
        f.get(5)?,
        f.get(6)?,
        f.get(7)?,
    ))
}

fn mensaje_historial_desde_fila(
    (_rowid, id, hilo, turno, rol, contenido, creado, bytes_salida): FilaPaginaMensaje,
) -> Result<MensajeHistorial, ErrorAlmacen> {
    let (completo, bytes_contenido) = match bytes_salida {
        Some(b) => (
            false,
            u64::try_from(b)
                .map_err(|_| ErrorAlmacen::DatoInvalido(format!("bytes de salida {b}")))?,
        ),
        None => (true, contenido.len() as u64),
    };
    let mensaje = Mensaje {
        id: parsear(&id)?,
        hilo: parsear(&hilo)?,
        turno: turno.as_deref().map(parsear).transpose()?,
        rol: Rol::desde_texto(&rol)
            .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("rol {rol}")))?,
        contenido,
        creado: Instante(creado),
    };
    Ok(MensajeHistorial {
        mensaje,
        completo,
        bytes_contenido,
    })
}

fn fila_checkpoint(f: &rusqlite::Row<'_>) -> rusqlite::Result<FilaCheckpoint> {
    Ok((f.get(0)?, f.get(1)?, f.get(2)?, f.get(3)?, f.get(4)?))
}

fn checkpoint_desde_fila(
    (turno, hilo, numero, referencia, commit): FilaCheckpoint,
) -> Result<CheckpointTurno, ErrorAlmacen> {
    Ok(CheckpointTurno {
        turno: parsear(&turno)?,
        hilo: parsear(&hilo)?,
        numero: u32::try_from(numero)
            .map_err(|_| ErrorAlmacen::DatoInvalido(format!("numero de checkpoint {numero}")))?,
        referencia,
        commit,
    })
}

type FilaCuota = (
    String,
    Option<i64>,
    Option<String>,
    Option<i64>,
    i64,
    Option<f64>,
    i64,
);

fn fila_cuota(f: &rusqlite::Row<'_>) -> rusqlite::Result<FilaCuota> {
    Ok((
        f.get(0)?,
        f.get(1)?,
        f.get(2)?,
        f.get(3)?,
        f.get(4)?,
        f.get(5)?,
        f.get(6)?,
    ))
}

fn cuota_desde_fila(
    (proveedor, usado_pct, ventana, reinicio, agotada, costo_usd, actualizado): FilaCuota,
) -> Result<EstadoCuota, ErrorAlmacen> {
    let usado_pct = usado_pct
        .map(|p| {
            u8::try_from(p)
                .ok()
                .filter(|p| *p <= 100)
                .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("porcentaje de cuota {p}")))
        })
        .transpose()?;
    Ok(EstadoCuota {
        proveedor,
        usado_pct,
        ventana,
        reinicio: reinicio.map(Instante),
        agotada: agotada != 0,
        costo_usd,
        actualizado: Instante(actualizado),
    })
}

fn leer_cuotas(conn: &Connection) -> Result<Vec<EstadoCuota>, ErrorAlmacen> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNAS_CUOTA} FROM cuotas ORDER BY proveedor"
    ))?;
    let filas = stmt
        .query_map([], fila_cuota)?
        .collect::<Result<Vec<_>, _>>()?;
    filas.into_iter().map(cuota_desde_fila).collect()
}

fn fila_hilo(f: &rusqlite::Row<'_>) -> rusqlite::Result<FilaHilo> {
    Ok((f.get(0)?, f.get(1)?, f.get(2)?, f.get(3)?, f.get(4)?))
}

fn fila_turno(f: &rusqlite::Row<'_>) -> rusqlite::Result<FilaTurno> {
    Ok((f.get(0)?, f.get(1)?, f.get(2)?, f.get(3)?, f.get(4)?))
}

fn fila_aprobacion(f: &rusqlite::Row<'_>) -> rusqlite::Result<FilaAprobacion> {
    Ok((f.get(0)?, f.get(1)?, f.get(2)?, f.get(3)?))
}

fn hilo_desde_fila(
    (id, proyecto, titulo, proveedor, estado): FilaHilo,
) -> Result<Hilo, ErrorAlmacen> {
    Ok(Hilo {
        id: parsear(&id)?,
        proyecto: parsear(&proyecto)?,
        titulo,
        proveedor,
        estado: EstadoHilo::desde_texto(&estado)
            .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("estado de hilo {estado}")))?,
    })
}

fn turno_desde_fila((id, hilo, estado, inicio, fin): FilaTurno) -> Result<Turno, ErrorAlmacen> {
    Ok(Turno {
        id: parsear(&id)?,
        hilo: parsear(&hilo)?,
        estado: EstadoTurno::desde_texto(&estado)
            .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("estado de turno {estado}")))?,
        inicio: Instante(inicio),
        fin: fin.map(Instante),
    })
}

fn aprobacion_desde_fila(
    (id, turno, descripcion, estado): FilaAprobacion,
) -> Result<Aprobacion, ErrorAlmacen> {
    Ok(Aprobacion {
        id: parsear::<AprobacionId>(&id)?,
        turno: parsear::<TurnoId>(&turno)?,
        descripcion,
        estado: EstadoAprobacion::desde_texto(&estado)
            .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("estado de aprobacion {estado}")))?,
    })
}

fn leer_proyectos(conn: &Connection) -> Result<Vec<Proyecto>, ErrorAlmacen> {
    let mut stmt = conn.prepare("SELECT id, nombre, ruta FROM proyectos ORDER BY rowid")?;
    let filas = stmt
        .query_map([], |f| {
            Ok((
                f.get::<_, String>(0)?,
                f.get::<_, String>(1)?,
                f.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    filas
        .into_iter()
        .map(|(id, nombre, ruta)| {
            Ok(Proyecto {
                id: parsear(&id)?,
                nombre,
                ruta,
            })
        })
        .collect()
}

fn leer_data_version(conn: &Connection) -> Result<i64, ErrorAlmacen> {
    Ok(conn.pragma_query_value(None, "data_version", |f| f.get(0))?)
}

/// Reconstruye el `Estado` desde las tablas proyectadas.
///
/// El llamador debe tener abierta una transaccion de lectura para que las
/// consultas vean un solo snapshot.
fn cargar_estado(conn: &Connection) -> Result<Estado, ErrorAlmacen> {
    let proyectos = leer_proyectos(conn)?;

    let mut stmt = conn.prepare("SELECT id, proyecto, titulo, proveedor, estado FROM hilos")?;
    let hilos = stmt
        .query_map([], fila_hilo)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(hilo_desde_fila)
        .collect::<Result<Vec<_>, _>>()?;

    let mut stmt = conn.prepare(SQL_CARGAR_TURNOS_ACTIVOS)?;
    let turnos = stmt
        .query_map([], fila_turno)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(turno_desde_fila)
        .collect::<Result<Vec<_>, _>>()?;

    let mut stmt = conn.prepare(SQL_CARGAR_APROBACIONES_PENDIENTES)?;
    let aprobaciones = stmt
        .query_map([], fila_aprobacion)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(aprobacion_desde_fila)
        .collect::<Result<Vec<_>, _>>()?;

    let mut stmt = conn.prepare("SELECT hilo, ruta, rama FROM worktrees_hilo")?;
    let worktrees = stmt
        .query_map([], |f| {
            Ok((
                f.get::<_, String>(0)?,
                f.get::<_, String>(1)?,
                f.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(h, ruta, rama)| {
            Ok(WorktreeHilo {
                hilo: parsear::<HiloId>(&h)?,
                ruta,
                rama,
            })
        })
        .collect::<Result<Vec<_>, ErrorAlmacen>>()?;

    // Solo los checkpoints de turnos activos: los demas no se consultan al decidir.
    let mut stmt = conn.prepare(SQL_CARGAR_CHECKPOINTS_ACTIVOS)?;
    let turnos_con_checkpoint = stmt
        .query_map([], |f| f.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .map(|t| parsear::<TurnoId>(t))
        .collect::<Result<Vec<_>, _>>()?;

    let cuotas = leer_cuotas(conn)?;

    Ok(Estado::cargar(
        proyectos,
        hilos,
        turnos,
        aprobaciones,
        worktrees,
        turnos_con_checkpoint,
        cuotas,
    ))
}

/// Estado persistido de los turnos y aprobaciones que refiere `comando` y que
/// no estan en `estado` (cerrados o inexistentes). Solo consulta por llave
/// primaria y solo para los ids ausentes de memoria.
fn historico_de(
    conn: &Connection,
    estado: &Estado,
    comando: &Comando,
) -> Result<HistoricoDecision, ErrorAlmacen> {
    let (turno, aprobacion) = match comando {
        Comando::IniciarTurno { id, .. } => (Some(*id), None),
        Comando::AgregarSalidaAsistente { turno, .. }
        | Comando::TerminarTurno { turno, .. }
        | Comando::CancelarTurno { turno }
        | Comando::RegistrarCheckpoint { turno, .. }
        | Comando::InterrumpirTurno { turno } => (Some(*turno), None),
        Comando::PedirAprobacion { id, turno, .. } => (Some(*turno), Some(*id)),
        Comando::ResolverAprobacion { id, .. } => (None, Some(*id)),
        Comando::CrearProyecto { .. }
        | Comando::CrearHilo { .. }
        | Comando::EnviarMensajeUsuario { .. }
        | Comando::AsignarWorktree { .. }
        | Comando::ActualizarCuota { .. } => (None, None),
    };
    let turno = match turno.filter(|t| estado.turno(*t).is_none()) {
        Some(t) => conn
            .query_row(SQL_HISTORICO_TURNO, params![t.to_string()], |f| {
                f.get::<_, String>(0)
            })
            .optional()?
            .map(|e| {
                EstadoTurno::desde_texto(&e)
                    .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("estado de turno {e}")))
            })
            .transpose()?,
        None => None,
    };
    let aprobacion = match aprobacion.filter(|a| estado.aprobacion(*a).is_none()) {
        Some(a) => conn
            .query_row(SQL_HISTORICO_APROBACION, params![a.to_string()], |f| {
                f.get::<_, String>(0)
            })
            .optional()?
            .map(|e| {
                EstadoAprobacion::desde_texto(&e)
                    .ok_or_else(|| ErrorAlmacen::DatoInvalido(format!("estado de aprobacion {e}")))
            })
            .transpose()?,
        None => None,
    };
    Ok(HistoricoDecision { turno, aprobacion })
}

/// Crea el archivo con modo 0600 si no existe y, si existe, lo ajusta a 0600.
/// Ignora las rutas especiales de SQLite (memoria, URI `file:`, cadena vacia).
#[cfg(unix)]
fn restringir_permisos(ruta: &Path) -> Result<(), ErrorAlmacen> {
    use std::fs::{OpenOptions, Permissions};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let texto = ruta.to_string_lossy();
    if texto.is_empty() || texto == ":memory:" || texto.starts_with("file:") {
        return Ok(());
    }
    let archivo = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(ruta)
        .map_err(|e| ErrorAlmacen::DatoInvalido(format!("no se pudo abrir la base: {e}")))?;
    archivo
        .set_permissions(Permissions::from_mode(0o600))
        .map_err(|e| {
            ErrorAlmacen::DatoInvalido(format!("no se pudieron ajustar los permisos: {e}"))
        })?;
    Ok(())
}

/// Exige que un UPDATE haya tocado exactamente una fila.
fn una_fila(afectadas: usize, que: &str) -> Result<(), ErrorAlmacen> {
    if afectadas == 1 {
        Ok(())
    } else {
        Err(ErrorAlmacen::Inconsistente(format!(
            "{que}: se esperaba 1 fila y fueron {afectadas}"
        )))
    }
}

/// Escribe en las tablas proyectadas el efecto de un evento.
fn proyectar(tx: &Transaction<'_>, evento: &Evento) -> Result<(), ErrorAlmacen> {
    match evento {
        Evento::ProyectoCreado { proyecto } => {
            tx.execute(
                "INSERT INTO proyectos (id, nombre, ruta) VALUES (?1, ?2, ?3)",
                params![proyecto.id.to_string(), proyecto.nombre, proyecto.ruta],
            )?;
        }
        Evento::HiloCreado { hilo } => {
            tx.execute(
                "INSERT INTO hilos (id, proyecto, titulo, proveedor, estado)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    hilo.id.to_string(),
                    hilo.proyecto.to_string(),
                    hilo.titulo,
                    hilo.proveedor,
                    hilo.estado.como_texto()
                ],
            )?;
        }
        Evento::MensajeAgregado { mensaje } => {
            if let Some(turno) = mensaje.turno {
                let hilo_turno: Option<String> = tx
                    .query_row(SQL_HILO_DE_TURNO, params![turno.to_string()], |f| f.get(0))
                    .optional()?;
                if hilo_turno.as_deref() != Some(mensaje.hilo.to_string().as_str()) {
                    return Err(ErrorAlmacen::Inconsistente(format!(
                        "el turno {turno} no pertenece al hilo {} del mensaje",
                        mensaje.hilo
                    )));
                }
            }
            let separar = mensaje.rol == Rol::Herramienta
                && mensaje.contenido.len() > MAX_RESUMEN_HERRAMIENTA;
            let contenido_tabla = if separar {
                resumir_herramienta(&mensaje.contenido)
            } else {
                mensaje.contenido.as_str()
            };
            let id_texto = mensaje.id.to_string();
            tx.execute(
                "INSERT INTO mensajes (id, hilo, turno, rol, contenido, creado)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id_texto,
                    mensaje.hilo.to_string(),
                    mensaje.turno.map(|t| t.to_string()),
                    mensaje.rol.como_texto(),
                    contenido_tabla,
                    mensaje.creado.0
                ],
            )?;
            if separar {
                let bytes = i64::try_from(mensaje.contenido.len()).map_err(|_| {
                    ErrorAlmacen::DatoInvalido(
                        "longitud de salida de herramienta fuera de rango".to_string(),
                    )
                })?;
                tx.execute(
                    "INSERT INTO salidas_herramienta (mensaje, bytes, contenido)
                     VALUES (?1, ?2, ?3)",
                    params![id_texto, bytes, mensaje.contenido],
                )?;
            }
        }
        Evento::TurnoIniciado { turno } => {
            let activos: i64 = tx.query_row(
                SQL_TURNOS_ACTIVOS_DE_HILO,
                params![
                    turno.hilo.to_string(),
                    EstadoTurno::Corriendo.como_texto(),
                    EstadoTurno::EsperandoAprobacion.como_texto()
                ],
                |f| f.get(0),
            )?;
            if activos > 0 {
                return Err(ErrorAlmacen::Inconsistente(format!(
                    "el hilo {} ya tiene un turno activo",
                    turno.hilo
                )));
            }
            tx.execute(
                "INSERT INTO turnos (id, hilo, estado, inicio, fin) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    turno.id.to_string(),
                    turno.hilo.to_string(),
                    turno.estado.como_texto(),
                    turno.inicio.0,
                    turno.fin.map(|i| i.0)
                ],
            )?;
            let n = tx.execute(
                "UPDATE hilos SET estado = ?1 WHERE id = ?2",
                params![EstadoHilo::Ocupado.como_texto(), turno.hilo.to_string()],
            )?;
            una_fila(n, "hilo del turno iniciado")?;
        }
        Evento::AprobacionSolicitada { aprobacion } => {
            if aprobacion.estado != EstadoAprobacion::Pendiente {
                return Err(ErrorAlmacen::Inconsistente(
                    "la aprobacion solicitada debe estar pendiente".to_string(),
                ));
            }
            tx.execute(
                "INSERT INTO aprobaciones (id, turno, descripcion, estado)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    aprobacion.id.to_string(),
                    aprobacion.turno.to_string(),
                    aprobacion.descripcion,
                    aprobacion.estado.como_texto()
                ],
            )?;
            let n = tx.execute(
                "UPDATE turnos SET estado = ?1 WHERE id = ?2 AND estado = ?3",
                params![
                    EstadoTurno::EsperandoAprobacion.como_texto(),
                    aprobacion.turno.to_string(),
                    EstadoTurno::Corriendo.como_texto()
                ],
            )?;
            una_fila(n, "turno de la aprobacion solicitada")?;
        }
        Evento::AprobacionResuelta {
            aprobacion,
            turno,
            estado,
        } => {
            if *estado == EstadoAprobacion::Pendiente {
                return Err(ErrorAlmacen::Inconsistente(
                    "una aprobacion no se resuelve como pendiente".to_string(),
                ));
            }
            let n = tx.execute(
                "UPDATE aprobaciones SET estado = ?1 WHERE id = ?2 AND turno = ?3 AND estado = ?4",
                params![
                    estado.como_texto(),
                    aprobacion.to_string(),
                    turno.to_string(),
                    EstadoAprobacion::Pendiente.como_texto()
                ],
            )?;
            una_fila(n, "aprobacion resuelta")?;
            // Solo vuelve a `corriendo` si estaba esperando (espejo de `aplicar`).
            tx.execute(
                "UPDATE turnos SET estado = ?1 WHERE id = ?2 AND estado = ?3",
                params![
                    EstadoTurno::Corriendo.como_texto(),
                    turno.to_string(),
                    EstadoTurno::EsperandoAprobacion.como_texto()
                ],
            )?;
        }
        Evento::TurnoTerminado {
            turno,
            hilo,
            estado,
            fin,
        } => {
            if !estado.es_terminal() {
                return Err(ErrorAlmacen::Inconsistente(
                    "el turno terminado debe quedar en un estado terminal".to_string(),
                ));
            }
            let n = tx.execute(
                "UPDATE turnos SET estado = ?1, fin = ?2
                 WHERE id = ?3 AND hilo = ?4 AND estado IN (?5, ?6)",
                params![
                    estado.como_texto(),
                    fin.0,
                    turno.to_string(),
                    hilo.to_string(),
                    EstadoTurno::Corriendo.como_texto(),
                    EstadoTurno::EsperandoAprobacion.como_texto()
                ],
            )?;
            una_fila(n, "turno terminado")?;
            let n = tx.execute(
                "UPDATE hilos SET estado = ?1 WHERE id = ?2",
                params![EstadoHilo::Inactivo.como_texto(), hilo.to_string()],
            )?;
            una_fila(n, "hilo del turno terminado")?;
        }
        Evento::WorktreeAsignado { worktree } => {
            if !ruta_worktree_valida(&worktree.ruta) || !rama_valida(&worktree.rama) {
                return Err(ErrorAlmacen::Inconsistente(
                    "la ruta o la rama del worktree no son validas".to_string(),
                ));
            }
            let clave = clave_ruta(&worktree.ruta);
            let mut stmt = tx.prepare("SELECT ruta FROM worktrees_hilo")?;
            let rutas = stmt
                .query_map([], |f| f.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);
            if rutas.iter().any(|r| clave_ruta(r) == clave) {
                return Err(ErrorAlmacen::Inconsistente(format!(
                    "la ruta de worktree {} ya esta asignada",
                    worktree.ruta
                )));
            }
            tx.execute(
                "INSERT INTO worktrees_hilo (hilo, ruta, rama) VALUES (?1, ?2, ?3)",
                params![worktree.hilo.to_string(), worktree.ruta, worktree.rama],
            )?;
        }
        Evento::CheckpointRegistrado { checkpoint } => {
            let hilo_turno: Option<String> = tx
                .query_row(
                    "SELECT hilo FROM turnos WHERE id = ?1 AND estado IN (?2, ?3)",
                    params![
                        checkpoint.turno.to_string(),
                        EstadoTurno::Corriendo.como_texto(),
                        EstadoTurno::EsperandoAprobacion.como_texto()
                    ],
                    |f| f.get(0),
                )
                .optional()?;
            if hilo_turno.as_deref() != Some(checkpoint.hilo.to_string().as_str()) {
                return Err(ErrorAlmacen::Inconsistente(format!(
                    "el checkpoint no corresponde a un turno activo del hilo {}",
                    checkpoint.hilo
                )));
            }
            if checkpoint.referencia != referencia_esperada(checkpoint.hilo, checkpoint.numero) {
                return Err(ErrorAlmacen::Inconsistente(
                    "la referencia del checkpoint no corresponde a su hilo y numero".to_string(),
                ));
            }
            tx.execute(
                "INSERT INTO checkpoints_turno (turno, hilo, numero, referencia, hash_commit)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    checkpoint.turno.to_string(),
                    checkpoint.hilo.to_string(),
                    i64::from(checkpoint.numero),
                    checkpoint.referencia,
                    checkpoint.commit
                ],
            )?;
        }
        Evento::CuotaActualizada { cuota } => {
            validar_cuota(cuota)?;
            tx.execute(
                "INSERT INTO cuotas (proveedor, usado_pct, ventana, reinicio, agotada, costo_usd, actualizado)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(proveedor) DO UPDATE SET
                     usado_pct = excluded.usado_pct,
                     ventana = excluded.ventana,
                     reinicio = excluded.reinicio,
                     agotada = excluded.agotada,
                     costo_usd = excluded.costo_usd,
                     actualizado = excluded.actualizado",
                params![
                    cuota.proveedor,
                    cuota.usado_pct,
                    cuota.ventana,
                    cuota.reinicio.map(|i| i.0),
                    cuota.agotada,
                    cuota.costo_usd,
                    cuota.actualizado.0
                ],
            )?;
        }
        // El aviso solo vive en el log y en las suscripciones.
        Evento::AvisoCuota { .. } => {}
    }
    Ok(())
}

/// Invariantes de una lectura de cuota antes de proyectarla.
fn validar_cuota(cuota: &EstadoCuota) -> Result<(), ErrorAlmacen> {
    if cuota.proveedor.trim().is_empty()
        || cuota.proveedor != normalizar_proveedor(&cuota.proveedor)
    {
        return Err(ErrorAlmacen::Inconsistente(
            "la cuota requiere un proveedor normalizado no vacio".to_string(),
        ));
    }
    if cuota.usado_pct.is_some_and(|p| p > 100) {
        return Err(ErrorAlmacen::Inconsistente(
            "el porcentaje de cuota supera 100".to_string(),
        ));
    }
    if cuota.costo_usd.is_some_and(|c| !c.is_finite() || c < 0.0) {
        return Err(ErrorAlmacen::Inconsistente(
            "el costo de cuota debe ser finito y no negativo".to_string(),
        ));
    }
    Ok(())
}

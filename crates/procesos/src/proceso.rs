//! `Proceso`: hijo en ejecución con stdio en pipe.

use std::collections::VecDeque;
use std::io;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::JoinHandle;

use crate::anillo::Anillo;
use crate::arbol::Arbol;
use crate::spec::Spec;

/// Línea de stdout: JSON válido o texto crudo.
#[derive(Debug, Clone, PartialEq)]
pub enum Linea {
    Json(serde_json::Value),
    Cruda(String),
    /// Línea que superó `Spec::max_bytes_linea`: se descartó entera sin
    /// acumularla. `bytes` es su tamaño total, saltos de línea incluidos.
    Truncada {
        bytes: u64,
    },
}

/// Cómo terminó el proceso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terminacion {
    pub codigo: Option<i32>,
    pub senal: Option<i32>,
    pub forzada: bool,
}

impl Terminacion {
    pub fn exito(&self) -> bool {
        !self.forzada && self.codigo == Some(0)
    }
}

/// Memoria del proceso hijo directo, en bytes.
///
/// `working_set_bytes` es la memoria física residente y `privada_bytes` el
/// commit privado. No incluye a los nietos (p. ej. `node.exe` lanzado por un
/// envoltorio `.cmd`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoriaProceso {
    pub working_set_bytes: u64,
    pub privada_bytes: u64,
}

/// Handle del hijo mientras no se haya cosechado; `None` en cuanto termina.
///
/// La tarea de espera lo invalida bajo el mutex antes de soltar el `Child`
/// (que cierra el handle), de modo que una consulta nunca usa un handle
/// cerrado o reutilizado por el SO.
#[cfg(windows)]
type HandleVivo = Arc<Mutex<Option<isize>>>;

const TOPE_EOF: Duration = Duration::from_secs(1);

/// Los permisos del presupuesto de bytes se cuentan en bloques de 1 KiB.
const BLOQUE: usize = 1024;

/// Línea encolada junto con los permisos de bytes que retiene mientras no se
/// consume.
struct Entrada {
    linea: Linea,
    coste: usize,
    _permisos: OwnedSemaphorePermit,
}

pub struct Proceso {
    pid: Option<u32>,
    stdin: Option<ChildStdin>,
    lineas: mpsc::Receiver<Entrada>,
    /// Líneas que `esperar` sacó del canal para no bloquear al hijo; se
    /// entregan antes que las del canal.
    retenidas: VecDeque<(Linea, usize)>,
    retenidas_coste: usize,
    /// Linea que `esperar_linea` saco del canal y aun no se entrego. Conserva
    /// sus permisos de bytes y no cuenta en los topes de `retenidas`.
    adelantada: Option<Entrada>,
    capacidad_lineas: usize,
    presupuesto: usize,
    stderr: Arc<Mutex<Anillo>>,
    term: watch::Receiver<Option<Terminacion>>,
    forzada: Arc<AtomicBool>,
    arbol: Arbol,
    lectores: Vec<JoinHandle<()>>,
    plazo_amable: Duration,
    #[cfg(windows)]
    handle_vivo: HandleVivo,
}

/// Lanza el proceso. Debe llamarse dentro de un runtime tokio.
pub fn lanzar(spec: Spec) -> io::Result<Proceso> {
    if spec.capacidad_lineas == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "capacidad_lineas debe ser mayor que 0",
        ));
    }
    if spec.max_bytes_en_vuelo == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "max_bytes_en_vuelo debe ser mayor que 0",
        ));
    }
    let mut cmd = spec.comando()?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Arbol::preparar(&mut cmd);
    let mut hijo = cmd.spawn()?;
    let (arbol, vigia) = match Arbol::asignar(&hijo) {
        Ok(v) => v,
        Err(e) => {
            // Fail-closed: sin garantía de kill del árbol no se sigue.
            let _ = hijo.start_kill();
            return Err(e);
        }
    };
    let pid = hijo.id();
    let stdin = hijo.stdin.take();
    let stdout = hijo.stdout.take();
    let stderr_pipe = hijo.stderr.take();

    let (tx, lineas) = mpsc::channel(spec.capacidad_lineas);
    let presupuesto = (spec.max_bytes_en_vuelo / BLOQUE).max(1);
    let semaforo = Arc::new(Semaphore::new(presupuesto));
    let mut lectores = Vec::new();
    if let Some(out) = stdout {
        let cola = Cola {
            tx,
            semaforo,
            presupuesto,
        };
        lectores.push(tokio::spawn(leer_stdout(out, cola, spec.max_bytes_linea)));
    }
    let stderr = Arc::new(Mutex::new(Anillo::new(spec.capacidad_stderr)));
    if let Some(err) = stderr_pipe {
        lectores.push(tokio::spawn(leer_stderr(err, Arc::clone(&stderr))));
    }

    let forzada = Arc::new(AtomicBool::new(false));
    let (tx_term, term) = watch::channel(None);
    let f = Arc::clone(&forzada);
    #[cfg(windows)]
    let handle_vivo: HandleVivo = Arc::new(Mutex::new(hijo.raw_handle().map(|h| h as isize)));
    #[cfg(windows)]
    let handle_espera = Arc::clone(&handle_vivo);
    tokio::spawn(async move {
        let estado = hijo.wait().await;
        // Hijo cosechado: mata ya a los residuales (Unix) con ventana mínima.
        vigia.hijo_cosechado();
        #[cfg(windows)]
        {
            *handle_espera.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        // El handle del hijo se cierra antes de publicar la terminación.
        drop(hijo);
        let t = Terminacion {
            codigo: estado.as_ref().ok().and_then(|s| s.code()),
            senal: estado.as_ref().ok().and_then(senal),
            forzada: f.load(Ordering::SeqCst),
        };
        let _ = tx_term.send(Some(t));
    });

    Ok(Proceso {
        pid,
        stdin,
        lineas,
        retenidas: VecDeque::new(),
        retenidas_coste: 0,
        adelantada: None,
        capacidad_lineas: spec.capacidad_lineas,
        presupuesto,
        stderr,
        term,
        forzada,
        arbol,
        lectores,
        plazo_amable: spec.plazo_amable,
        #[cfg(windows)]
        handle_vivo,
    })
}

#[cfg(unix)]
fn senal(st: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    st.signal()
}

#[cfg(not(unix))]
fn senal(_st: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// Lee stdout por líneas sin acumular nunca más de `max` bytes por línea.
///
/// Una línea que excede el tope se descarta hasta su salto de línea y se
/// reporta como `Linea::Truncada`; la lectura posterior sigue normal.
async fn leer_stdout(out: tokio::process::ChildStdout, tx: Cola, max: usize) {
    let mut lector = BufReader::new(out);
    let mut buf: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    let mut descartando = false;
    loop {
        let (consumir, completa) = {
            let trozo = match lector.fill_buf().await {
                Ok(t) if !t.is_empty() => t,
                _ => break,
            };
            let (n, completa) = match trozo.iter().position(|b| *b == b'\n') {
                Some(p) => (p + 1, true),
                None => (trozo.len(), false),
            };
            total += n as u64;
            if !descartando {
                if buf.len() + n > max {
                    descartando = true;
                    buf = Vec::new();
                } else {
                    buf.extend_from_slice(&trozo[..n]);
                }
            }
            (n, completa)
        };
        lector.consume(consumir);
        if completa {
            if !emitir_linea(&mut buf, total, descartando, &tx).await {
                return;
            }
            total = 0;
            descartando = false;
        }
    }
    // EOF sin salto de línea final: la última línea parcial también se emite.
    if total > 0 {
        emitir_linea(&mut buf, total, descartando, &tx).await;
    }
}

/// Canal de salida con contrapresión por líneas (capacidad del canal) y por
/// bytes (semáforo en bloques de 1 KiB).
struct Cola {
    tx: mpsc::Sender<Entrada>,
    semaforo: Arc<Semaphore>,
    presupuesto: usize,
}

/// Emite la línea acumulada; devuelve `false` si el receptor ya no existe.
///
/// Si el consumidor no lee, el canal lleno o el presupuesto de bytes agotado
/// hacen esperar al lector, que deja de vaciar el pipe y el hijo se bloquea
/// al escribir (contrapresión). Los permisos se piden por el tamaño de la
/// línea, limitado al presupuesto total para que una línea enorme pueda
/// pasar sola.
async fn emitir_linea(buf: &mut Vec<u8>, total: u64, descartada: bool, cola: &Cola) -> bool {
    let (linea, bytes) = if descartada {
        (Linea::Truncada { bytes: total }, 0)
    } else {
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if buf.is_empty() {
            return true;
        }
        let bytes = buf.len();
        let linea = match serde_json::from_slice(buf) {
            Ok(v) => Linea::Json(v),
            Err(_) => Linea::Cruda(String::from_utf8_lossy(buf).into_owned()),
        };
        (linea, bytes)
    };
    buf.clear();
    let coste = bytes.div_ceil(BLOQUE).clamp(1, cola.presupuesto);
    let Ok(permisos) = Arc::clone(&cola.semaforo)
        .acquire_many_owned(u32::try_from(coste).unwrap_or(u32::MAX))
        .await
    else {
        return false;
    };
    let entrada = Entrada {
        linea,
        coste,
        _permisos: permisos,
    };
    cola.tx.send(entrada).await.is_ok()
}

async fn leer_stderr(mut err: tokio::process::ChildStderr, anillo: Arc<Mutex<Anillo>>) {
    let mut buf = vec![0u8; 8192];
    loop {
        match err.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Ok(mut a) = anillo.lock() {
                    a.empujar(&buf[..n]);
                }
            }
        }
    }
}

impl Proceso {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub async fn escribir_json(&mut self, v: &serde_json::Value) -> io::Result<()> {
        let linea = serde_json::to_string(v).map_err(io::Error::other)?;
        self.escribir_linea(&linea).await
    }

    pub async fn escribir_linea(&mut self, linea: &str) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "stdin cerrado"))?;
        stdin.write_all(linea.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await
    }

    pub async fn cerrar_stdin(&mut self) -> io::Result<()> {
        match self.stdin.take() {
            Some(mut s) => match s.shutdown().await {
                // Si el hijo ya cerró su extremo, el stdin queda cerrado igual.
                Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e),
                _ => Ok(()),
            },
            None => Ok(()),
        }
    }

    pub async fn siguiente_linea(&mut self) -> Option<Linea> {
        if let Some((l, coste)) = self.retenidas.pop_front() {
            self.retenidas_coste = self.retenidas_coste.saturating_sub(coste);
            return Some(l);
        }
        if let Some(e) = self.adelantada.take() {
            return Some(e.linea);
        }
        self.lineas.recv().await.map(|e| e.linea)
    }

    /// Espera hasta que `siguiente_linea` pueda responder sin esperar: hay una
    /// linea lista o stdout se cerro.
    ///
    /// No consume nada y se puede cancelar en cualquier punto sin perder
    /// lineas; llamarla varias veces seguidas no cambia lo que se entrega.
    pub async fn esperar_linea(&mut self) {
        if !self.retenidas.is_empty() || self.adelantada.is_some() {
            return;
        }
        // `recv` se puede cancelar; la linea solo se guarda cuando ya llego.
        if let Some(e) = self.lineas.recv().await {
            self.adelantada = Some(e);
        }
    }

    /// Memoria actual del hijo directo; `None` si ya terminó o fuera de Windows.
    #[cfg(windows)]
    pub fn memoria(&self) -> Option<MemoriaProceso> {
        let guard = self.handle_vivo.lock().unwrap_or_else(|e| e.into_inner());
        let handle = (*guard)?;
        // La consulta ocurre con el guard tomado: la tarea de espera no puede
        // soltar el `Child` (y cerrar el handle) mientras tanto.
        let c = win32job::utils::get_process_memory_info(handle).ok()?;
        Some(MemoriaProceso {
            working_set_bytes: c.working_set_size as u64,
            privada_bytes: c.private_usage as u64,
        })
    }

    /// Memoria actual del hijo directo; `None` si ya terminó o fuera de Windows.
    #[cfg(not(windows))]
    pub fn memoria(&self) -> Option<MemoriaProceso> {
        None
    }

    pub fn stderr_reciente(&self) -> String {
        self.stderr.lock().map(|a| a.texto()).unwrap_or_default()
    }

    pub fn terminacion(&self) -> watch::Receiver<Option<Terminacion>> {
        self.term.clone()
    }

    async fn evento(&self) -> io::Result<Terminacion> {
        let mut rx = self.term.clone();
        let t = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| io::Error::other("se perdió la tarea de espera"))?;
        (*t).ok_or_else(|| io::Error::other("sin terminación"))
    }

    /// Guarda una línea sacada del canal si cabe en los topes de líneas y de
    /// bytes; si no, la descarta. Sus permisos se liberan en ambos casos.
    fn retener(&mut self, e: Entrada) {
        // La linea adelantada puede exceder el tope como mucho en una linea, ya
        // acotada por el tamano maximo de linea.
        // La linea adelantada es anterior a cualquiera que llegue ahora: pasa
        // delante para conservar el orden.
        if let Some(a) = self.adelantada.take() {
            self.retenidas_coste += a.coste;
            self.retenidas.push_back((a.linea, a.coste));
        }
        if self.retenidas.len() < self.capacidad_lineas
            && self.retenidas_coste + e.coste <= self.presupuesto
        {
            self.retenidas_coste += e.coste;
            self.retenidas.push_back((e.linea, e.coste));
        }
    }

    /// Espera a que los lectores terminen (con plazo). Con `vaciando`, sigue
    /// sacando líneas del canal para que un lector bloqueado pueda avanzar.
    async fn drenar(&mut self, vaciando: bool) {
        for mut h in std::mem::take(&mut self.lectores) {
            // Un nieto que heredó los pipes no debe colgarnos. Un lector
            // bloqueado por un canal lleno que nadie consume se aborta al
            // vencer el plazo; las líneas ya encoladas siguen disponibles.
            if !vaciando {
                if tokio::time::timeout(TOPE_EOF, &mut h).await.is_err() {
                    h.abort();
                }
                continue;
            }
            let plazo = tokio::time::sleep(TOPE_EOF);
            tokio::pin!(plazo);
            let mut abierto = true;
            loop {
                tokio::select! {
                    _ = &mut h => break,
                    () = &mut plazo => {
                        h.abort();
                        break;
                    }
                    e = self.lineas.recv(), if abierto => match e {
                        Some(e) => self.retener(e),
                        None => abierto = false,
                    },
                }
            }
        }
    }

    /// Espera la terminación del hijo sin bloquearlo: mientras espera sigue
    /// sacando líneas del canal. Se conservan para `siguiente_linea` hasta
    /// `capacidad_lineas` líneas y el presupuesto de bytes; el resto se
    /// descarta.
    pub async fn esperar(&mut self) -> io::Result<Terminacion> {
        let mut rx = self.term.clone();
        let mut abierto = true;
        let t = loop {
            tokio::select! {
                r = rx.wait_for(Option::is_some) => {
                    let t = r.map_err(|_| io::Error::other("se perdió la tarea de espera"))?;
                    break (*t).ok_or_else(|| io::Error::other("sin terminación"))?;
                }
                e = self.lineas.recv(), if abierto => match e {
                    Some(e) => self.retener(e),
                    None => abierto = false,
                },
            }
        };
        self.drenar(true).await;
        Ok(t)
    }

    pub async fn cancelar(&mut self) -> io::Result<Terminacion> {
        let _ = self.cerrar_stdin().await;
        let amable = tokio::time::timeout(self.plazo_amable, self.evento()).await;
        if amable.is_err() {
            self.forzada.store(true, Ordering::SeqCst);
        }
        self.arbol.matar();
        let t = self.evento().await?;
        self.drenar(false).await;
        Ok(t)
    }
}

impl Drop for Proceso {
    fn drop(&mut self) {
        self.arbol.matar();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Al consumir una línea retenida se devuelve su coste al contador.
    #[tokio::test]
    async fn consumir_lineas_retenidas_libera_su_coste() {
        let exe = std::env::current_exe().expect("exe");
        let mut p = lanzar(Spec::new(exe).args(["--list"])).expect("lanzar");
        tokio::time::timeout(Duration::from_secs(30), p.esperar())
            .await
            .expect("plazo")
            .expect("esperar");
        assert!(p.retenidas_coste > 0, "debía retener alguna línea");
        while tokio::time::timeout(Duration::from_secs(30), p.siguiente_linea())
            .await
            .expect("plazo")
            .is_some()
        {}
        assert_eq!(p.retenidas_coste, 0);
    }
}

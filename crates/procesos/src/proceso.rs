//! `Proceso`: hijo en ejecución con stdio en pipe.

use std::io;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::anillo::Anillo;
use crate::arbol::Arbol;
use crate::spec::Spec;

/// Línea de stdout: JSON válido o texto crudo.
#[derive(Debug, Clone, PartialEq)]
pub enum Linea {
    Json(serde_json::Value),
    Cruda(String),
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

const TOPE_EOF: Duration = Duration::from_secs(1);

pub struct Proceso {
    pid: Option<u32>,
    stdin: Option<ChildStdin>,
    lineas: mpsc::UnboundedReceiver<Linea>,
    stderr: Arc<Mutex<Anillo>>,
    term: watch::Receiver<Option<Terminacion>>,
    forzada: Arc<AtomicBool>,
    arbol: Arbol,
    lectores: Vec<JoinHandle<()>>,
    plazo_amable: Duration,
}

/// Lanza el proceso. Debe llamarse dentro de un runtime tokio.
pub fn lanzar(spec: Spec) -> io::Result<Proceso> {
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

    let (tx, lineas) = mpsc::unbounded_channel();
    let mut lectores = Vec::new();
    if let Some(out) = stdout {
        lectores.push(tokio::spawn(leer_stdout(out, tx)));
    }
    let stderr = Arc::new(Mutex::new(Anillo::new(spec.capacidad_stderr)));
    if let Some(err) = stderr_pipe {
        lectores.push(tokio::spawn(leer_stderr(err, Arc::clone(&stderr))));
    }

    let forzada = Arc::new(AtomicBool::new(false));
    let (tx_term, term) = watch::channel(None);
    let f = Arc::clone(&forzada);
    tokio::spawn(async move {
        let estado = hijo.wait().await;
        // Hijo cosechado: mata ya a los residuales (Unix) con ventana mínima.
        vigia.hijo_cosechado();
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
        stderr,
        term,
        forzada,
        arbol,
        lectores,
        plazo_amable: spec.plazo_amable,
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

async fn leer_stdout(out: tokio::process::ChildStdout, tx: mpsc::UnboundedSender<Linea>) {
    let mut lector = BufReader::new(out);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match lector.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        let linea = match serde_json::from_slice(&buf) {
            Ok(v) => Linea::Json(v),
            Err(_) => Linea::Cruda(String::from_utf8_lossy(&buf).into_owned()),
        };
        if tx.send(linea).is_err() {
            break;
        }
    }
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
        self.lineas.recv().await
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

    async fn drenar(&mut self) {
        for h in std::mem::take(&mut self.lectores) {
            // Un nieto que heredó los pipes no debe colgarnos.
            let _ = tokio::time::timeout(TOPE_EOF, h).await;
        }
    }

    pub async fn esperar(&mut self) -> io::Result<Terminacion> {
        let t = self.evento().await?;
        self.drenar().await;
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
        self.drenar().await;
        Ok(t)
    }
}

impl Drop for Proceso {
    fn drop(&mut self) {
        self.arbol.matar();
    }
}

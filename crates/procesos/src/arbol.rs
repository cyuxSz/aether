//! Control del árbol de procesos: Job Object (Windows) o grupo de procesos (Unix).
//!
//! Fail-closed: si no se puede garantizar el kill del árbol, `asignar`
//! devuelve error y el llamador debe matar al hijo recién creado.
//!
//! Límites de memoria: no se imponen topes duros al árbol.
//! - Unix: no se aplica `RLIMIT_AS`. V8/Node reserva grandes rangos de memoria
//!   virtual que nunca llega a usar, y un tope de espacio de direcciones lo
//!   haría fallar al arrancar aunque la memoria real consumida fuera pequeña.
//! - Windows: `win32job` 2.1 solo expone el recorte blando del working set; los
//!   límites duros de commit del Job Object (`JOB_OBJECT_LIMIT_JOB_MEMORY` y
//!   `JOB_OBJECT_LIMIT_PROCESS_MEMORY`) y su notificación requerirían llamadas
//!   directas a la API de Win32 con código `unsafe`, que este workspace prohíbe.
//!
//! El consumo del hijo se puede observar con `Proceso::memoria` y el heap de V8
//! se acota desde los adaptadores con `NODE_OPTIONS=--max-old-space-size`.

use std::io;

use tokio::process::{Child, Command};

#[cfg(windows)]
pub(crate) struct Arbol {
    job: Option<win32job::Job>,
}

/// Parte del árbol que usa la tarea de espera al cosechar al hijo.
#[cfg(windows)]
pub(crate) struct Vigia;

#[cfg(windows)]
impl Vigia {
    /// En Windows el Job Object (kill-on-close) cubre a los residuales al
    /// soltarse el `Proceso`; no hay nada que hacer al cosechar.
    pub(crate) fn hijo_cosechado(&self) {}
}

#[cfg(windows)]
impl Arbol {
    pub(crate) fn preparar(_cmd: &mut Command) {}

    pub(crate) fn asignar(hijo: &Child) -> io::Result<(Self, Vigia)> {
        let job = win32job::Job::create_with_limit_info(
            win32job::ExtendedLimitInfo::new().limit_kill_on_job_close(),
        )
        .map_err(|e| io::Error::other(format!("no se pudo crear el Job Object: {e}")))?;
        let handle = hijo
            .raw_handle()
            .ok_or_else(|| io::Error::other("el hijo no tiene handle"))?;
        job.assign_process(handle as isize)
            .map_err(|e| io::Error::other(format!("no se pudo asignar al Job Object: {e}")))?;
        Ok((Self { job: Some(job) }, Vigia))
    }

    /// Soltar el Job cierra su handle y el SO mata todo el árbol.
    pub(crate) fn matar(&mut self) {
        self.job = None;
    }
}

/// pgid compartido entre `Arbol` y `Vigia`; quien lo toma primero señala y
/// ya nadie vuelve a señalar ese grupo.
#[cfg(unix)]
type Pgid = std::sync::Arc<std::sync::Mutex<Option<i32>>>;

#[cfg(unix)]
pub(crate) struct Arbol {
    pgid: Pgid,
}

#[cfg(unix)]
pub(crate) struct Vigia {
    pgid: Pgid,
}

#[cfg(unix)]
fn matar_grupo(pgid: &Pgid) {
    let mut g = pgid.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pgid) = g.take() {
        // El grupo ya puede no existir; el error no importa.
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pgid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[cfg(unix)]
impl Vigia {
    /// Se llama desde la tarea de espera apenas se cosecha al hijo: mata a
    /// los residuales del grupo con la ventana mínima y deja el pgid
    /// consumido, de modo que `matar()`/`Drop` no lo vuelven a señalar.
    ///
    /// Ventana que queda: entre que el SO cosecha al hijo (`wait` retorna) y
    /// este `killpg`, el grupo existe solo si tiene residuales vivos (el pgid
    /// no se puede reutilizar mientras algún miembro viva). Si el grupo
    /// quedara vacío y el SO reutilizara ese número como pgid de otro grupo
    /// en ese intervalo de microsegundos, se señalaría un grupo ajeno; el
    /// riesgo es teórico pero no nulo. Un `matar()` concurrente que tome el
    /// pgid antes de esta llamada sufre la misma ventana.
    pub(crate) fn hijo_cosechado(&self) {
        matar_grupo(&self.pgid);
    }
}

#[cfg(unix)]
impl Arbol {
    pub(crate) fn preparar(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub(crate) fn asignar(hijo: &Child) -> io::Result<(Self, Vigia)> {
        let pgid = hijo
            .id()
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| io::Error::other("no se pudo obtener el grupo de procesos del hijo"))?;
        let pgid: Pgid = std::sync::Arc::new(std::sync::Mutex::new(Some(pgid)));
        Ok((
            Self {
                pgid: std::sync::Arc::clone(&pgid),
            },
            Vigia { pgid },
        ))
    }

    pub(crate) fn matar(&mut self) {
        matar_grupo(&self.pgid);
    }
}

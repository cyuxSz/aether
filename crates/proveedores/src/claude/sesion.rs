//! Ciclo de vida de una sesión del CLI de Claude Code sobre `aether-procesos`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use aether_procesos::{Spec, Terminacion};

use crate::{EstadoEnvio, ModoEnvio};

use super::ErrorClaude;
use super::protocolo::{DecisionAprobacion, EventoClaude};

/// Límite de mensajes encolados localmente en espera del fin de turno.
pub const MAX_COLA_SEGUIMIENTO: usize = 16;

/// Límite de solicitudes de aprobación pendientes simultáneas.
pub const MAX_APROBACIONES_PENDIENTES: usize = 64;

/// Configuración para iniciar una sesión del CLI de Claude Code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigClaude {
    /// Ejecutable a invocar (por defecto `"claude"`).
    pub programa: OsString,
    /// Directorio de trabajo del subproceso.
    pub cwd: Option<PathBuf>,
    /// Modelo opcional (`--model <modelo>`).
    pub modelo: Option<String>,
    /// Identificador de sesión a reanudar (`--resume <id>`).
    pub reanudar: Option<String>,
    /// Solicita eventos parciales (`--include-partial-messages`).
    pub incluir_mensajes_parciales: bool,
    /// Variables de entorno adicionales sobre la lista blanca del runner.
    pub env: Vec<(OsString, OsString)>,
    /// Plazo de cierre amable antes de matar el árbol al cancelar.
    pub plazo_amable: Option<Duration>,
}

impl Default for ConfigClaude {
    fn default() -> Self {
        Self {
            programa: OsString::from("claude"),
            cwd: None,
            modelo: None,
            reanudar: None,
            incluir_mensajes_parciales: false,
            env: Vec::new(),
            plazo_amable: None,
        }
    }
}

impl ConfigClaude {
    /// Valida y construye la lista de argumentos del CLI.
    pub fn argumentos(&self) -> Result<Vec<String>, ErrorClaude> {
        todo!("pendiente de implementar")
    }
}

/// Valida `config` y construye el `Spec` listo para `aether_procesos::lanzar`.
pub fn construir_spec(config: &ConfigClaude) -> Result<Spec, ErrorClaude> {
    let _ = config;
    todo!("pendiente de implementar")
}

/// Sesión activa del CLI de Claude Code sobre pipes stdio.
pub struct SesionClaude {
    _priv: (),
}

impl SesionClaude {
    /// Lanza el proceso y envía el handshake `initialize` por stdin.
    pub async fn iniciar(config: ConfigClaude) -> Result<Self, ErrorClaude> {
        let _ = config;
        todo!("pendiente de implementar")
    }

    /// Envía un mensaje de usuario según el modo indicado.
    pub async fn enviar_mensaje(
        &mut self,
        contenido: impl Into<String>,
        modo: ModoEnvio,
    ) -> Result<EstadoEnvio, ErrorClaude> {
        let _ = (contenido.into(), modo);
        todo!("pendiente de implementar")
    }

    /// Lee y decodifica el siguiente evento del subproceso (`None` al llegar EOF).
    pub async fn siguiente_evento(&mut self) -> Result<Option<EventoClaude>, ErrorClaude> {
        todo!("pendiente de implementar")
    }

    /// Responde a una solicitud de aprobación (`can_use_tool`) pendiente.
    pub async fn responder_aprobacion(
        &mut self,
        request_id: &str,
        decision: DecisionAprobacion,
    ) -> Result<(), ErrorClaude> {
        let _ = (request_id, decision);
        todo!("pendiente de implementar")
    }

    /// Interrumpe el turno activo mediante `control_request` (`interrupt`).
    pub async fn interrumpir_turno(&mut self) -> Result<String, ErrorClaude> {
        todo!("pendiente de implementar")
    }

    /// Cancela toda la sesión matando el árbol de procesos.
    pub async fn cancelar(&mut self) -> Result<Terminacion, ErrorClaude> {
        todo!("pendiente de implementar")
    }

    /// Cierra stdin y espera la terminación ordenada del subproceso.
    pub async fn cerrar(&mut self) -> Result<Terminacion, ErrorClaude> {
        todo!("pendiente de implementar")
    }

    /// Identificador de sesión reportado por el CLI, si ya se recibió.
    pub fn session_id(&self) -> Option<&str> {
        todo!("pendiente de implementar")
    }

    /// Indica si hay un turno actualmente en curso.
    pub fn turno_activo(&self) -> bool {
        todo!("pendiente de implementar")
    }

    /// Cantidad de mensajes de seguimiento esperando el fin de turno.
    pub fn pendientes_seguimiento(&self) -> usize {
        todo!("pendiente de implementar")
    }

    /// Cantidad de solicitudes de aprobación aún sin responder.
    pub fn aprobaciones_pendientes(&self) -> usize {
        todo!("pendiente de implementar")
    }

    /// Últimos bytes registrados en stderr del subproceso.
    pub fn stderr_reciente(&self) -> String {
        todo!("pendiente de implementar")
    }

    /// PID del proceso hijo, si está disponible.
    pub fn pid(&self) -> Option<u32> {
        todo!("pendiente de implementar")
    }
}

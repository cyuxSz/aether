//! Sesión unificada de agentes sobre despacho estático por enum.

use std::collections::{HashMap, VecDeque};

use aether_procesos::Terminacion;

use crate::acp::{self, ConfigAcp, ErrorAcp, EventoAcp, IdRpc, OpcionPermiso, SesionAcp};
use crate::claude::{self, ConfigClaude, ErrorClaude, SesionClaude};
use crate::{Capacidades, EstadoEnvio, ModoEnvio};

use super::ErrorAgente;
use super::evento::{
    DecisionAgente, EventoAgente, IdAprobacion, IdAprobacionInterno, TraductorClaude,
    resolver_decision_acp, resolver_decision_claude, sesion_lista_acp, traducir_acp,
};

/// Configuración para iniciar una sesión con un proveedor soportado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigAgente {
    Claude(ConfigClaude),
    Acp(ConfigAcp),
}

impl ConfigAgente {
    /// Capacidades declaradas por el proveedor configurado.
    pub fn capacidades(&self) -> Capacidades {
        match self {
            Self::Claude(_) => claude::capacidades(),
            Self::Acp(_) => acp::capacidades(),
        }
    }
}

impl From<ConfigClaude> for ConfigAgente {
    fn from(config: ConfigClaude) -> Self {
        Self::Claude(config)
    }
}

impl From<ConfigAcp> for ConfigAgente {
    fn from(config: ConfigAcp) -> Self {
        Self::Acp(config)
    }
}

/// Resultado de [`SesionAgente::paso`].
#[derive(Clone, Debug, PartialEq)]
pub enum PasoAgente {
    /// Evento listo para entregar.
    Evento(EventoAgente),
    /// Se proceso una linea que no produjo eventos.
    SinEvento,
    /// El agente cerro su salida.
    Fin,
}

/// Sesión activa de un agente unificado con despacho estático por enum.
///
/// Seguridad: los textos de los eventos que entrega provienen del subproceso
/// y no son confiables; deben escaparse antes de mostrarse al usuario.
pub struct SesionAgente {
    interno: SesionInterna,
}

enum SesionInterna {
    Claude {
        sesion: Box<SesionClaude>,
        traductor: TraductorClaude,
        pendientes: VecDeque<EventoAgente>,
    },
    Acp {
        sesion: Box<SesionAcp>,
        pendientes: VecDeque<EventoAgente>,
        /// Opciones ofrecidas por cada solicitud realmente pendiente en `sesion`.
        aprobaciones: HashMap<IdRpc, Vec<OpcionPermiso>>,
    },
}

fn desconocida_claude(e: ErrorClaude) -> ErrorAgente {
    match e {
        ErrorClaude::AprobacionDesconocida(id) => ErrorAgente::AprobacionDesconocida(id),
        otro => ErrorAgente::Claude(otro),
    }
}

fn desconocida_acp(e: ErrorAcp) -> ErrorAgente {
    match e {
        ErrorAcp::AprobacionDesconocida(id) => ErrorAgente::AprobacionDesconocida(id),
        otro => ErrorAgente::Acp(otro),
    }
}

impl SesionAgente {
    /// Inicia el subproceso del proveedor seleccionado y prepara la sesión.
    pub async fn iniciar(config: ConfigAgente) -> Result<Self, ErrorAgente> {
        let interno = match config {
            ConfigAgente::Claude(c) => SesionInterna::Claude {
                sesion: Box::new(SesionClaude::iniciar(c).await?),
                traductor: TraductorClaude::new(),
                pendientes: VecDeque::new(),
            },
            ConfigAgente::Acp(c) => {
                let sesion = Box::new(SesionAcp::iniciar(c).await?);
                let mut pendientes = VecDeque::new();
                pendientes.push_back(sesion_lista_acp(sesion.info_sesion()));
                SesionInterna::Acp {
                    sesion,
                    pendientes,
                    aprobaciones: HashMap::new(),
                }
            }
        };
        Ok(Self { interno })
    }

    /// Envía un mensaje de usuario según el modo indicado.
    pub async fn enviar_mensaje(
        &mut self,
        contenido: impl Into<String>,
        modo: ModoEnvio,
    ) -> Result<EstadoEnvio, ErrorAgente> {
        match &mut self.interno {
            SesionInterna::Claude { sesion, .. } => {
                Ok(sesion.enviar_mensaje(contenido, modo).await?)
            }
            SesionInterna::Acp { sesion, .. } => Ok(sesion.enviar_mensaje(contenido, modo).await?),
        }
    }

    /// Lee y traduce el siguiente evento normalizado (`None` al llegar EOF).
    pub async fn siguiente_evento(&mut self) -> Result<Option<EventoAgente>, ErrorAgente> {
        loop {
            self.esperar_evento().await;
            match self.paso().await? {
                PasoAgente::Evento(ev) => return Ok(Some(ev)),
                PasoAgente::Fin => return Ok(None),
                PasoAgente::SinEvento => {}
            }
        }
    }

    /// Espera hasta que [`Self::paso`] pueda avanzar sin esperar salida nueva
    /// del agente. No consume nada y se puede cancelar sin perder eventos.
    pub async fn esperar_evento(&mut self) {
        match &mut self.interno {
            SesionInterna::Claude {
                sesion, pendientes, ..
            } => {
                if pendientes.is_empty() {
                    sesion.esperar_evento().await;
                }
            }
            SesionInterna::Acp {
                sesion, pendientes, ..
            } => {
                if pendientes.is_empty() {
                    sesion.esperar_evento().await;
                }
            }
        }
    }

    /// Entrega un evento ya traducido o procesa como mucho una linea del
    /// agente. Tras [`Self::esperar_evento`] no espera salida nueva; solo puede
    /// esperar escrituras al agente.
    pub async fn paso(&mut self) -> Result<PasoAgente, ErrorAgente> {
        match &mut self.interno {
            SesionInterna::Claude {
                sesion,
                traductor,
                pendientes,
            } => {
                if let Some(ev) = pendientes.pop_front() {
                    return Ok(PasoAgente::Evento(ev));
                }
                let Some(evento) = sesion.siguiente_evento().await? else {
                    traductor.reiniciar();
                    return Ok(PasoAgente::Fin);
                };
                // El traductor reinicia su estado por turno al traducir el resultado.
                pendientes.extend(traductor.traducir(evento));
            }
            SesionInterna::Acp {
                sesion,
                pendientes,
                aprobaciones,
            } => {
                if let Some(ev) = pendientes.pop_front() {
                    return Ok(PasoAgente::Evento(ev));
                }
                let antes = sesion.aprobaciones_pendientes();
                let leido = sesion.siguiente_evento().await;
                // El mapa local solo conserva solicitudes que la sesión retiene.
                if sesion.aprobaciones_pendientes() == 0 {
                    aprobaciones.clear();
                }
                let Some(evento) = leido? else {
                    aprobaciones.clear();
                    return Ok(PasoAgente::Fin);
                };
                match &evento {
                    EventoAcp::SolicitudPermiso(sol)
                        if sesion.aprobaciones_pendientes() > antes =>
                    {
                        aprobaciones.insert(sol.id.clone(), sol.opciones.clone());
                    }
                    EventoAcp::Resultado(_) | EventoAcp::ErrorTurno(_) => aprobaciones.clear(),
                    _ => {}
                }
                pendientes.extend(traducir_acp(evento));
            }
        }
        let pendientes = match &mut self.interno {
            SesionInterna::Claude { pendientes, .. } | SesionInterna::Acp { pendientes, .. } => {
                pendientes
            }
        };
        Ok(pendientes
            .pop_front()
            .map_or(PasoAgente::SinEvento, PasoAgente::Evento))
    }

    /// Responde a una solicitud de aprobación pendiente identificada por `id`.
    ///
    /// Si la decisión no está disponible para la solicitud, esta sigue
    /// pendiente y se puede responder con otra decisión.
    pub async fn responder_aprobacion(
        &mut self,
        id: &IdAprobacion,
        decision: DecisionAgente,
    ) -> Result<(), ErrorAgente> {
        match (&mut self.interno, &id.0) {
            (SesionInterna::Claude { sesion, .. }, IdAprobacionInterno::Claude(request_id)) => {
                let decision = resolver_decision_claude(decision)?;
                sesion
                    .responder_aprobacion(request_id, decision)
                    .await
                    .map_err(desconocida_claude)
            }
            (
                SesionInterna::Acp {
                    sesion,
                    aprobaciones,
                    ..
                },
                IdAprobacionInterno::Acp(id_rpc),
            ) => {
                let Some(opciones) = aprobaciones.get(id_rpc) else {
                    return Err(ErrorAgente::AprobacionDesconocida(id.to_string()));
                };
                let decision = resolver_decision_acp(&decision, opciones)?;
                let resultado = sesion.responder_aprobacion(id_rpc, decision).await;
                // La sesión retira la solicitud antes de escribir; solo una opción
                // inválida la deja pendiente.
                if !matches!(resultado, Err(ErrorAcp::OpcionPermisoInvalida(_))) {
                    aprobaciones.remove(id_rpc);
                }
                resultado.map_err(desconocida_acp)
            }
            _ => Err(ErrorAgente::AprobacionDesconocida(id.to_string())),
        }
    }

    /// Interrumpe el turno activo sin cerrar la sesión.
    pub async fn interrumpir_turno(&mut self) -> Result<(), ErrorAgente> {
        match &mut self.interno {
            SesionInterna::Claude { sesion, .. } => {
                sesion.interrumpir_turno().await?;
                Ok(())
            }
            SesionInterna::Acp {
                sesion,
                aprobaciones,
                ..
            } => {
                let resultado = sesion.interrumpir_turno().await;
                if sesion.aprobaciones_pendientes() == 0 {
                    aprobaciones.clear();
                }
                Ok(resultado?)
            }
        }
    }

    /// Cancela toda la sesión terminando el árbol de procesos del agente.
    pub async fn cancelar(&mut self) -> Result<Terminacion, ErrorAgente> {
        match &mut self.interno {
            SesionInterna::Claude { sesion, .. } => Ok(sesion.cancelar().await?),
            SesionInterna::Acp {
                sesion,
                aprobaciones,
                ..
            } => {
                aprobaciones.clear();
                Ok(sesion.cancelar().await?)
            }
        }
    }

    /// Cierra stdin y espera la terminación ordenada del subproceso.
    pub async fn cerrar(&mut self) -> Result<Terminacion, ErrorAgente> {
        match &mut self.interno {
            SesionInterna::Claude { sesion, .. } => Ok(sesion.cerrar().await?),
            SesionInterna::Acp {
                sesion,
                aprobaciones,
                ..
            } => {
                aprobaciones.clear();
                Ok(sesion.cerrar().await?)
            }
        }
    }

    /// Identificador de sesión reportado por el proveedor, si ya está disponible.
    pub fn session_id(&self) -> Option<&str> {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.session_id(),
            SesionInterna::Acp { sesion, .. } => Some(sesion.session_id()),
        }
    }

    /// Indica si la sesión es de Claude Code (y no de un agente ACP).
    pub fn es_claude(&self) -> bool {
        matches!(self.interno, SesionInterna::Claude { .. })
    }

    /// Capacidades declaradas por el proveedor activo.
    pub fn capacidades(&self) -> Capacidades {
        match &self.interno {
            SesionInterna::Claude { .. } => claude::capacidades(),
            SesionInterna::Acp { .. } => acp::capacidades(),
        }
    }

    /// Indica si hay un turno actualmente en curso.
    pub fn turno_activo(&self) -> bool {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.turno_activo(),
            SesionInterna::Acp { sesion, .. } => sesion.turno_activo(),
        }
    }

    /// Cantidad de mensajes de seguimiento esperando el fin de turno.
    pub fn pendientes_seguimiento(&self) -> usize {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.pendientes_seguimiento(),
            SesionInterna::Acp { sesion, .. } => sesion.pendientes_seguimiento(),
        }
    }

    /// Cantidad de solicitudes de aprobación aún sin responder.
    pub fn aprobaciones_pendientes(&self) -> usize {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.aprobaciones_pendientes(),
            SesionInterna::Acp { sesion, .. } => sesion.aprobaciones_pendientes(),
        }
    }

    /// Últimos bytes registrados en stderr del subproceso.
    ///
    /// Seguridad: contenido no confiable del agente; debe escaparse antes de mostrarlo.
    pub fn stderr_reciente(&self) -> String {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.stderr_reciente(),
            SesionInterna::Acp { sesion, .. } => sesion.stderr_reciente(),
        }
    }

    /// Terminación del subproceso si ya terminó; `None` si sigue en marcha.
    pub fn terminacion_actual(&self) -> Option<Terminacion> {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.terminacion_actual(),
            SesionInterna::Acp { sesion, .. } => sesion.terminacion_actual(),
        }
    }

    /// PID del proceso hijo, si está disponible.
    pub fn pid(&self) -> Option<u32> {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.pid(),
            SesionInterna::Acp { sesion, .. } => sesion.pid(),
        }
    }

    /// Memoria actual del subproceso; `None` si ya terminó o la plataforma no
    /// permite medirla.
    pub fn memoria(&self) -> Option<aether_procesos::MemoriaProceso> {
        match &self.interno {
            SesionInterna::Claude { sesion, .. } => sesion.memoria(),
            SesionInterna::Acp { sesion, .. } => sesion.memoria(),
        }
    }
}

//! Puente entre la interfaz y los motores de hilo, fuera del hilo de la UI.
//!
//! El puente no crea ningun hilo ni runtime hasta el primer envio de un
//! mensaje. A partir de ahi un hilo de fondo con un runtime Tokio de un solo
//! hilo mantiene una sesion por `HiloId`, atiende las ordenes de la interfaz y
//! reenvia los eventos del motor por un canal asincrono.
//!
//! Cada hilo tiene como mucho una tarea de sesion y un motor vivos. Cuando el
//! agente termina, la misma tarea cierra el motor y, si quedaron mensajes
//! encolados, abre otro; solo al no quedar nada suelta su canal de ordenes.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use aether_core::almacen::Almacen;
use aether_core::ids::{AprobacionId, HiloId};
use aether_motor::{Avance, ErrorMotor, EventoMotor, MotorHilo};
use aether_proveedores::agente::{ConfigAgente, DecisionAgente};
use tokio::sync::mpsc;
use tokio::task::LocalSet;

use crate::modelo_hilo::config_agente_para_hilo;

/// Tiempo maximo que se espera al cierre ordenado de las sesiones.
const PLAZO_APAGADO: Duration = Duration::from_secs(10);

/// Conversacion con un agente vinculada a un hilo.
pub trait MotorConversacion: Send {
    fn enviar_mensaje(&mut self, contenido: String)
    -> impl Future<Output = Result<(), ErrorMotor>>;
    /// Resuelve cuando hay salida del agente lista para procesar. No consume
    /// nada y se puede cancelar en cualquier punto sin perder salida.
    fn esperar_salida(&mut self) -> impl Future<Output = ()>;
    /// Procesa como mucho una unidad de salida ya disponible. Puede esperar
    /// escrituras al agente, pero nunca salida nueva.
    fn procesar_salida(&mut self) -> impl Future<Output = Result<Avance, ErrorMotor>>;
    fn resolver_aprobacion(
        &mut self,
        aprobacion: AprobacionId,
        decision: DecisionAgente,
    ) -> impl Future<Output = Result<(), ErrorMotor>>;
    fn interrumpir_turno(&mut self) -> impl Future<Output = Result<(), ErrorMotor>>;
    fn turno_activo(&self) -> bool;
    fn cerrar(&mut self) -> impl Future<Output = ()>;
}

/// Crea motores para los hilos que reciben su primer mensaje.
pub trait FabricaMotor: Send + Sync + 'static {
    type Motor: MotorConversacion + 'static;

    fn iniciar(
        &self,
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        config: ConfigAgente,
    ) -> impl Future<Output = Result<Self::Motor, ErrorMotor>>;
}

impl MotorConversacion for MotorHilo {
    async fn enviar_mensaje(&mut self, contenido: String) -> Result<(), ErrorMotor> {
        MotorHilo::enviar_mensaje(self, contenido).await.map(|_| ())
    }

    async fn esperar_salida(&mut self) {
        MotorHilo::esperar_salida(self).await;
    }

    async fn procesar_salida(&mut self) -> Result<Avance, ErrorMotor> {
        MotorHilo::procesar_salida(self).await
    }

    async fn resolver_aprobacion(
        &mut self,
        aprobacion: AprobacionId,
        decision: DecisionAgente,
    ) -> Result<(), ErrorMotor> {
        MotorHilo::resolver_aprobacion(self, aprobacion, decision).await
    }

    async fn interrumpir_turno(&mut self) -> Result<(), ErrorMotor> {
        MotorHilo::interrumpir_turno(self).await
    }

    fn turno_activo(&self) -> bool {
        MotorHilo::turno_activo(self).is_some()
    }

    async fn cerrar(&mut self) {
        if MotorHilo::cerrar(self).await.is_err() {
            let _ = MotorHilo::cancelar(self).await;
        }
    }
}

/// Fabrica de produccion: lanza el subproceso del agente con `MotorHilo`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FabricaReal;

impl FabricaMotor for FabricaReal {
    type Motor = MotorHilo;

    async fn iniciar(
        &self,
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        config: ConfigAgente,
    ) -> Result<MotorHilo, ErrorMotor> {
        MotorHilo::iniciar(almacen, hilo, config).await
    }
}

/// Orden de la interfaz para un hilo.
#[derive(Clone, Debug, PartialEq)]
pub enum OrdenHilo {
    EnviarMensaje {
        hilo: HiloId,
        contenido: String,
    },
    ResolverAprobacion {
        hilo: HiloId,
        aprobacion: AprobacionId,
        decision: DecisionAgente,
    },
    InterrumpirTurno {
        hilo: HiloId,
    },
}

impl OrdenHilo {
    pub fn hilo(&self) -> HiloId {
        match self {
            Self::EnviarMensaje { hilo, .. }
            | Self::ResolverAprobacion { hilo, .. }
            | Self::InterrumpirTurno { hilo } => *hilo,
        }
    }
}

/// Aviso del fondo hacia la interfaz.
#[derive(Clone, Debug, PartialEq)]
pub enum NotificacionHilo {
    /// El mensaje se registro y el agente lo recibio.
    TurnoIniciado {
        hilo: HiloId,
    },
    /// Evento del motor ya aplicado en el almacen.
    Evento {
        hilo: HiloId,
        evento: EventoMotor,
    },
    AprobacionResuelta {
        hilo: HiloId,
        aprobacion: AprobacionId,
    },
    AprobacionFallida {
        hilo: HiloId,
        aprobacion: AprobacionId,
        mensaje: String,
    },
    TurnoInterrumpido {
        hilo: HiloId,
    },
    /// Fallo al iniciar, enviar, interrumpir o leer del agente.
    Error {
        hilo: HiloId,
        mensaje: String,
    },
    /// La sesion termino; el proximo mensaje arranca otra.
    SesionCerrada {
        hilo: HiloId,
    },
}

impl NotificacionHilo {
    pub fn hilo(&self) -> HiloId {
        match self {
            Self::TurnoIniciado { hilo }
            | Self::Evento { hilo, .. }
            | Self::AprobacionResuelta { hilo, .. }
            | Self::AprobacionFallida { hilo, .. }
            | Self::TurnoInterrumpido { hilo }
            | Self::Error { hilo, .. }
            | Self::SesionCerrada { hilo } => *hilo,
        }
    }

    /// Indica si el aviso puede cambiar el estado del hilo en la barra.
    pub fn cambia_estado_hilo(&self) -> bool {
        match self {
            Self::Evento { evento, .. } => matches!(
                evento,
                EventoMotor::TurnoFinalizado { .. } | EventoMotor::TurnoAbortadoPorCaida { .. }
            ),
            Self::AprobacionResuelta { .. } | Self::AprobacionFallida { .. } => false,
            _ => true,
        }
    }
}

enum Mensaje {
    Orden(OrdenHilo),
    Apagar,
}

type Arranque = Box<
    dyn FnOnce(
            mpsc::UnboundedReceiver<Mensaje>,
            std_mpsc::Sender<()>,
        ) -> std::io::Result<JoinHandle<()>>
        + Send,
>;

struct Fondo {
    ordenes: mpsc::UnboundedSender<Mensaje>,
    terminado: std_mpsc::Receiver<()>,
    hilo: JoinHandle<()>,
}

struct Interno {
    arranque: Option<Arranque>,
    fondo: Option<Fondo>,
}

/// Puente perezoso hacia los motores; cierra todas las sesiones al soltarse.
pub struct PuenteMotor {
    interno: Mutex<Interno>,
    notificador: mpsc::UnboundedSender<NotificacionHilo>,
}

impl PuenteMotor {
    /// Crea el puente sin lanzar nada y devuelve el receptor de avisos.
    pub fn nuevo<F: FabricaMotor>(
        almacen: Arc<Mutex<Almacen>>,
        fabrica: F,
    ) -> (Self, mpsc::UnboundedReceiver<NotificacionHilo>) {
        let (notificador, receptor) = mpsc::unbounded_channel();
        let avisos = notificador.clone();
        let arranque: Arranque = Box::new(move |ordenes, terminado| {
            std::thread::Builder::new()
                .name("aether-motor".into())
                .spawn(move || {
                    ejecutar_fondo(almacen, fabrica, ordenes, avisos);
                    let _ = terminado.send(());
                })
        });
        let puente = Self {
            interno: Mutex::new(Interno {
                arranque: Some(arranque),
                fondo: None,
            }),
            notificador,
        };
        (puente, receptor)
    }

    /// Indica si el hilo de fondo ya se lanzo.
    pub fn arrancado(&self) -> bool {
        self.interno
            .lock()
            .map(|i| i.fondo.is_some())
            .unwrap_or(false)
    }

    /// Entrega una orden sin bloquear. Solo un `EnviarMensaje` arranca el fondo.
    pub fn enviar(&self, orden: OrdenHilo) {
        let hilo = orden.hilo();
        let Ok(mut interno) = self.interno.lock() else {
            self.avisar_error(hilo, "el puente con el agente quedó inutilizable");
            return;
        };
        if interno.fondo.is_none() {
            if !matches!(orden, OrdenHilo::EnviarMensaje { .. }) {
                drop(interno);
                self.avisar_error(hilo, "no hay una sesión activa del agente");
                return;
            }
            let Some(arranque) = interno.arranque.take() else {
                drop(interno);
                self.avisar_error(hilo, "el puente con el agente ya se cerró");
                return;
            };
            let (ordenes, receptor) = mpsc::unbounded_channel();
            let (terminado_tx, terminado) = std_mpsc::channel();
            match arranque(receptor, terminado_tx) {
                Ok(h) => {
                    interno.fondo = Some(Fondo {
                        ordenes,
                        terminado,
                        hilo: h,
                    });
                }
                Err(e) => {
                    drop(interno);
                    self.avisar_error(hilo, &format!("no se pudo lanzar el hilo del agente: {e}"));
                    return;
                }
            }
        }
        let enviado = interno
            .fondo
            .as_ref()
            .is_some_and(|f| f.ordenes.send(Mensaje::Orden(orden)).is_ok());
        drop(interno);
        if !enviado {
            self.avisar_error(hilo, "el hilo del agente terminó");
        }
    }

    fn avisar_error(&self, hilo: HiloId, mensaje: &str) {
        let _ = self.notificador.send(NotificacionHilo::Error {
            hilo,
            mensaje: mensaje.to_owned(),
        });
    }

    /// Cierra ordenadamente todas las sesiones, con un plazo maximo.
    pub fn apagar(&self) {
        let fondo = match self.interno.lock() {
            Ok(mut i) => {
                i.arranque = None;
                i.fondo.take()
            }
            Err(e) => e.into_inner().fondo.take(),
        };
        let Some(fondo) = fondo else {
            return;
        };
        let _ = fondo.ordenes.send(Mensaje::Apagar);
        if fondo.terminado.recv_timeout(PLAZO_APAGADO).is_ok() {
            let _ = fondo.hilo.join();
        }
    }
}

impl Drop for PuenteMotor {
    fn drop(&mut self) {
        self.apagar();
    }
}

fn ejecutar_fondo<F: FabricaMotor>(
    almacen: Arc<Mutex<Almacen>>,
    fabrica: F,
    ordenes: mpsc::UnboundedReceiver<Mensaje>,
    avisos: mpsc::UnboundedSender<NotificacionHilo>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            avisar_todos(
                ordenes,
                &avisos,
                &format!("no se pudo crear el runtime: {e}"),
            );
            return;
        }
    };
    let local = LocalSet::new();
    local.block_on(
        &runtime,
        bucle_principal(almacen, Arc::new(fabrica), ordenes, avisos),
    );
}

/// Sin runtime, responde con error a lo que ya estuviera encolado.
fn avisar_todos(
    mut ordenes: mpsc::UnboundedReceiver<Mensaje>,
    avisos: &mpsc::UnboundedSender<NotificacionHilo>,
    mensaje: &str,
) {
    while let Ok(m) = ordenes.try_recv() {
        if let Mensaje::Orden(o) = m {
            let _ = avisos.send(NotificacionHilo::Error {
                hilo: o.hilo(),
                mensaje: mensaje.to_owned(),
            });
        }
    }
}

async fn bucle_principal<F: FabricaMotor>(
    almacen: Arc<Mutex<Almacen>>,
    fabrica: Arc<F>,
    mut ordenes: mpsc::UnboundedReceiver<Mensaje>,
    avisos: mpsc::UnboundedSender<NotificacionHilo>,
) {
    let mut sesiones: HashMap<HiloId, mpsc::UnboundedSender<OrdenHilo>> = HashMap::new();
    let mut tareas = Vec::new();
    while let Some(mensaje) = ordenes.recv().await {
        let orden = match mensaje {
            Mensaje::Orden(o) => o,
            Mensaje::Apagar => break,
        };
        let hilo = orden.hilo();
        // Mientras la tarea de la sesion no suelte su receptor, ella atiende la
        // orden aunque su motor este cerrandose.
        let orden = match sesiones.get(&hilo) {
            Some(tx) => match tx.send(orden) {
                Ok(()) => continue,
                Err(e) => e.0,
            },
            None => orden,
        };
        sesiones.remove(&hilo);
        let OrdenHilo::EnviarMensaje { contenido, .. } = orden else {
            let _ = avisos.send(NotificacionHilo::Error {
                hilo,
                mensaje: "no hay una sesión activa del agente".into(),
            });
            continue;
        };
        let (tx, rx) = mpsc::unbounded_channel();
        sesiones.insert(hilo, tx);
        tareas.retain(|t: &tokio::task::JoinHandle<()>| !t.is_finished());
        tareas.push(tokio::task::spawn_local(sesion(
            Arc::clone(&almacen),
            Arc::clone(&fabrica),
            hilo,
            contenido,
            rx,
            avisos.clone(),
        )));
    }
    // Al soltar los emisores cada sesion cierra su motor.
    sesiones.clear();
    for tarea in tareas {
        let _ = tarea.await;
    }
}

/// Resuelve la configuracion del agente con el almacen bloqueado brevemente.
fn resolver_config(almacen: &Mutex<Almacen>, hilo: HiloId) -> Result<ConfigAgente, String> {
    let guard = almacen
        .lock()
        .map_err(|_| "el almacén quedó envenenado".to_owned())?;
    let estado = guard.estado();
    let h = estado
        .hilo(hilo)
        .ok_or_else(|| "el hilo ya no existe".to_owned())?;
    Ok(config_agente_para_hilo(h, estado.proyecto(h.proyecto)))
}

/// Tarea de la sesion de un hilo.
///
/// Abre un motor con `primer_mensaje` y lo atiende hasta que el agente termina
/// o se cierran las ordenes. Tras cerrar el motor, un mensaje que ya estaba
/// encolado abre otro en esta misma tarea; asi nunca conviven dos motores del
/// mismo hilo.
async fn sesion<F: FabricaMotor>(
    almacen: Arc<Mutex<Almacen>>,
    fabrica: Arc<F>,
    hilo: HiloId,
    primer_mensaje: String,
    mut ordenes: mpsc::UnboundedReceiver<OrdenHilo>,
    avisos: mpsc::UnboundedSender<NotificacionHilo>,
) {
    let avisar = |n: NotificacionHilo| {
        let _ = avisos.send(n);
    };
    let mut siguiente = Some(primer_mensaje);
    while let Some(contenido) = siguiente.take() {
        let abierta = match abrir(&almacen, fabrica.as_ref(), hilo, contenido, &avisar).await {
            Some(mut motor) => {
                conversar(&mut motor, hilo, &mut ordenes, &avisar).await;
                motor.cerrar().await;
                true
            }
            None => false,
        };
        // Desde aqui hasta el final de la tarea no hay ningun `.await`: en el
        // runtime de un solo hilo nadie puede encolar una orden entre la ultima
        // comprobacion y la liberacion del receptor.
        siguiente = tomar_pendientes(&mut ordenes, hilo, &avisar);
        if siguiente.is_none() && abierta {
            avisar(NotificacionHilo::SesionCerrada { hilo });
        }
    }
}

/// Inicia un motor y le envia el primer mensaje. `None` si no arranco.
async fn abrir<F: FabricaMotor>(
    almacen: &Arc<Mutex<Almacen>>,
    fabrica: &F,
    hilo: HiloId,
    contenido: String,
    avisar: &impl Fn(NotificacionHilo),
) -> Option<F::Motor> {
    let config = match resolver_config(almacen, hilo) {
        Ok(c) => c,
        Err(mensaje) => {
            avisar(NotificacionHilo::Error { hilo, mensaje });
            return None;
        }
    };
    let mut motor = match fabrica.iniciar(Arc::clone(almacen), hilo, config).await {
        Ok(m) => m,
        Err(e) => {
            avisar(NotificacionHilo::Error {
                hilo,
                mensaje: format!("no se pudo iniciar el agente: {e}"),
            });
            return None;
        }
    };
    match motor.enviar_mensaje(contenido).await {
        Ok(()) => avisar(NotificacionHilo::TurnoIniciado { hilo }),
        Err(e) => avisar(NotificacionHilo::Error {
            hilo,
            mensaje: e.to_string(),
        }),
    }
    Some(motor)
}

/// Atiende ordenes y salida del agente hasta que este termina o se cierran
/// las ordenes.
///
/// Solo compiten la recepcion de una orden y la espera de salida, que se
/// pueden cancelar sin perder nada. El procesamiento de la salida ya lista
/// corre fuera de esa carrera y nunca se corta a medias; las ordenes que
/// llegan entretanto se atienden justo despues.
async fn conversar<M: MotorConversacion>(
    motor: &mut M,
    hilo: HiloId,
    ordenes: &mut mpsc::UnboundedReceiver<OrdenHilo>,
    avisar: &impl Fn(NotificacionHilo),
) {
    loop {
        tokio::select! {
            biased;
            orden = ordenes.recv() => match orden {
                Some(orden) => atender(motor, hilo, orden, avisar).await,
                None => return,
            },
            () = motor.esperar_salida() => match motor.procesar_salida().await {
                Ok(Avance::Evento(evento)) => avisar(NotificacionHilo::Evento { hilo, evento }),
                Ok(Avance::SinEvento) => {}
                Ok(Avance::Fin) => return,
                Err(e) => {
                    avisar(NotificacionHilo::Error { hilo, mensaje: e.to_string() });
                    return;
                }
            },
        }
    }
}

/// Responde, sin esperar, a las ordenes encoladas cuando no hay motor.
///
/// Devuelve el primer mensaje pendiente, que reabre la sesion; las ordenes
/// posteriores quedan en el canal para esa sesion nueva.
fn tomar_pendientes(
    ordenes: &mut mpsc::UnboundedReceiver<OrdenHilo>,
    hilo: HiloId,
    avisar: &impl Fn(NotificacionHilo),
) -> Option<String> {
    while let Ok(orden) = ordenes.try_recv() {
        match orden {
            OrdenHilo::EnviarMensaje { contenido, .. } => return Some(contenido),
            OrdenHilo::ResolverAprobacion { aprobacion, .. } => {
                avisar(NotificacionHilo::AprobacionFallida {
                    hilo,
                    aprobacion,
                    mensaje: "la sesión del agente terminó".into(),
                });
            }
            OrdenHilo::InterrumpirTurno { .. } => {
                avisar(NotificacionHilo::TurnoInterrumpido { hilo });
            }
        }
    }
    None
}

async fn atender<M: MotorConversacion>(
    motor: &mut M,
    hilo: HiloId,
    orden: OrdenHilo,
    avisar: &impl Fn(NotificacionHilo),
) {
    match orden {
        OrdenHilo::EnviarMensaje { contenido, .. } => match motor.enviar_mensaje(contenido).await {
            Ok(()) => avisar(NotificacionHilo::TurnoIniciado { hilo }),
            Err(e) => avisar(NotificacionHilo::Error {
                hilo,
                mensaje: e.to_string(),
            }),
        },
        OrdenHilo::ResolverAprobacion {
            aprobacion,
            decision,
            ..
        } => match motor.resolver_aprobacion(aprobacion, decision).await {
            Ok(()) => avisar(NotificacionHilo::AprobacionResuelta { hilo, aprobacion }),
            Err(e) => avisar(NotificacionHilo::AprobacionFallida {
                hilo,
                aprobacion,
                mensaje: e.to_string(),
            }),
        },
        OrdenHilo::InterrumpirTurno { .. } => {
            // Si el turno ya termino no hay nada que interrumpir.
            if !motor.turno_activo() {
                avisar(NotificacionHilo::TurnoInterrumpido { hilo });
                return;
            }
            match motor.interrumpir_turno().await {
                Ok(()) => avisar(NotificacionHilo::TurnoInterrumpido { hilo }),
                Err(e) => avisar(NotificacionHilo::Error {
                    hilo,
                    mensaje: e.to_string(),
                }),
            }
        }
    }
}

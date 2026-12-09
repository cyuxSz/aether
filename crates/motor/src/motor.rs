//! Coordinación entre `SesionAgente` y `Almacen` para un hilo.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aether_core::almacen::{Almacen, SesionGuardada};
use aether_core::dominio::{EstadoAprobacion, EstadoCuota, EstadoTurno, Instante};
use aether_core::ids::{AprobacionId, HiloId, MensajeId, ProyectoId, TurnoId};
use aether_core::orquestador::{Comando, ErrorDecision, Evento, decidir};
use aether_procesos::{MemoriaProceso, Terminacion};
use aether_proveedores::ModoEnvio;
use aether_proveedores::agente::{
    ConfigAgente, DecisionAgente, EventoAgente, IdAprobacion, LecturaCuota, OpcionesAprobacion,
    PasoAgente, RazonFinTurno, SesionAgente,
};

use crate::error::ErrorMotor;

/// Plazo de inactividad más corto admitido antes de cerrar el subproceso.
///
/// Cerrar antes invalidaría la caché de prompts del proveedor y encarecería
/// el siguiente turno más de lo que ahorra en memoria.
pub const PLAZO_INACTIVIDAD_MINIMO: Duration = Duration::from_secs(10 * 60);

/// Plazo de inactividad usado cuando el llamador no indica uno.
pub const PLAZO_INACTIVIDAD_DEFECTO: Duration = Duration::from_secs(15 * 60);

/// Máximo de solicitudes de aprobación retenidas en espera por defecto; coincide
/// con el máximo de aprobaciones pendientes de las sesiones de agente.
pub const MAX_APROBACIONES_EN_ESPERA: usize =
    aether_proveedores::claude::MAX_APROBACIONES_PENDIENTES;

/// Tamaño máximo en bytes del texto parcial acumulado antes de volcarlo al almacén.
pub const MAX_BYTES_BUFER_TEXTO: usize = 8 * 1024 * 1024;

/// Tipo con el que se guarda en el almacén la sesión de Claude Code.
const TIPO_SESION_CLAUDE: &str = "claude";
/// Tipo con el que se guarda en el almacén la sesión de un agente ACP.
const TIPO_SESION_ACP: &str = "acp";

/// Evento emitido por `MotorHilo` tras sincronizar la sesión del agente con el almacén.
#[derive(Clone, Debug, PartialEq)]
pub enum EventoMotor {
    /// Evento del agente reenviado para consumo en vivo.
    Agente(EventoAgente),
    /// Solicitud de aprobación ya registrada en el almacén con su identificador de dominio.
    AprobacionSolicitada {
        aprobacion: AprobacionId,
        turno: TurnoId,
        herramienta: String,
        descripcion: String,
        opciones: OpcionesAprobacion,
    },
    /// Cierre del turno ya reflejado en el almacén.
    TurnoFinalizado {
        turno: TurnoId,
        estado: EstadoTurno,
        razon: RazonFinTurno,
        mensaje_error: Option<String>,
    },
    /// El subproceso terminó sin `FinTurno` y el turno activo se cerró como fallido.
    TurnoAbortadoPorCaida { turno: TurnoId },
    /// Lectura de cuota del proveedor ya registrada en el almacén.
    CuotaActualizada { cuota: EstadoCuota },
    /// La cuota del proveedor cruzó el umbral de aviso o se agotó.
    AvisoCuota { cuota: EstadoCuota, umbral_pct: u8 },
}

/// Resultado de [`MotorHilo::procesar_salida`].
#[derive(Clone, Debug, PartialEq)]
pub enum Avance {
    /// Evento ya aplicado en el almacén.
    Evento(EventoMotor),
    /// Se procesó salida del agente que no produjo eventos.
    SinEvento,
    /// El agente cerró su salida y no queda nada por entregar.
    Fin,
}

/// Solicitud de aprobación recibida mientras otra sigue pendiente en el almacén.
struct SolicitudEnEspera {
    id: IdAprobacion,
    herramienta: String,
    descripcion: String,
    opciones: OpcionesAprobacion,
}

/// Estado del subproceso del agente vinculado al motor.
enum EstadoSesion {
    Activa(Box<SesionAgente>),
    /// El subproceso se cerró por inactividad en el límite de un turno.
    PausadaPorInactividad,
}

fn error_pausada() -> ErrorMotor {
    ErrorMotor::EstadoInvalido("la sesión está pausada por inactividad".to_owned())
}

/// Forma en que se cierra un turno en el almacén.
#[derive(Clone, Copy)]
enum Cierre {
    Exito,
    Fallo,
    Cancelado,
}

/// Motor que conecta una `SesionAgente` con el `Almacen` compartido para un hilo.
///
/// Debe existir como máximo un `MotorHilo` activo por hilo. El motor valida el
/// estado del hilo al vincularse, pero no impide que otro motor se cree sobre el
/// mismo hilo; esa exclusividad debe garantizarla quien los crea.
pub struct MotorHilo {
    almacen: Arc<Mutex<Almacen>>,
    hilo: HiloId,
    /// Proveedor del hilo, usado como clave de cuota.
    proveedor: String,
    sesion: EstadoSesion,
    /// Configuración con la que se lanzó la sesión, para relanzarla tras una
    /// pausa por inactividad. `None` si la sesión se vinculó ya iniciada.
    config_base: Option<ConfigAgente>,
    /// Último identificador de sesión conocido, conservado durante la pausa.
    ultimo_session_id: Option<String>,
    /// Tipo con el que se guarda la sesión del hilo en el almacén.
    tipo_sesion: &'static str,
    /// Identificador de sesión que el almacén ya tiene guardado para el hilo.
    sesion_guardada: Option<String>,
    /// Ya se avisó de un fallo al guardar la sesión (se avisa una sola vez).
    fallo_guardado_avisado: bool,
    ultima_actividad: Instant,
    turno: Option<TurnoId>,
    /// Texto parcial del asistente aún no persistido.
    bufer_texto: String,
    a_agente: HashMap<AprobacionId, IdAprobacion>,
    a_dominio: HashMap<IdAprobacion, AprobacionId>,
    aprobaciones_en_espera: VecDeque<SolicitudEnEspera>,
    /// Tope de `aprobaciones_en_espera`; las que lo superan se deniegan.
    max_en_espera: usize,
    /// Eventos ya procesados que se entregan antes de leer de la sesión.
    salida: VecDeque<EventoMotor>,
}

/// Ejecuta `f` con el almacén bloqueado; el guard no sale de esta función síncrona.
fn con_almacen<T>(
    almacen: &Mutex<Almacen>,
    f: impl FnOnce(&mut Almacen) -> Result<T, ErrorMotor>,
) -> Result<T, ErrorMotor> {
    let mut guard = almacen
        .lock()
        .map_err(|_| ErrorMotor::EstadoInvalido("el almacén quedó envenenado".to_owned()))?;
    f(&mut guard)
}

/// Persiste el texto acumulado si tiene contenido y el turno sigue corriendo.
///
/// El texto solo se consume cuando queda confirmado (o es solo espacios); si el
/// turno no está en `Corriendo` se conserva para volcarlo más adelante.
fn volcar_texto(
    almacen: &mut Almacen,
    turno: TurnoId,
    texto: &mut String,
) -> Result<(), ErrorMotor> {
    if texto.trim().is_empty() {
        texto.clear();
        return Ok(());
    }
    let corriendo = almacen.estado().turno(turno).map(|t| t.estado) == Some(EstadoTurno::Corriendo);
    if corriendo {
        almacen.ejecutar(
            Comando::AgregarSalidaAsistente {
                id: MensajeId::nuevo(),
                turno,
                contenido: texto.clone(),
            },
            Instante::ahora(),
        )?;
        texto.clear();
    }
    Ok(())
}

/// Estado persistido de una aprobación perteneciente a algún turno del hilo.
fn estado_aprobacion_persistida(
    almacen: &Almacen,
    hilo: HiloId,
    aprobacion: AprobacionId,
) -> Result<Option<EstadoAprobacion>, ErrorMotor> {
    for turno in almacen.turnos_de_hilo(hilo)? {
        if let Some(x) = almacen
            .aprobaciones_de_turno(turno.id)?
            .into_iter()
            .find(|x| x.id == aprobacion)
        {
            return Ok(Some(x.estado));
        }
    }
    Ok(None)
}

/// Tipo de sesión guardada que corresponde a una configuración.
fn tipo_de_config(config: &ConfigAgente) -> &'static str {
    match config {
        ConfigAgente::Claude(_) => TIPO_SESION_CLAUDE,
        ConfigAgente::Acp(_) => TIPO_SESION_ACP,
    }
}

/// Completa `config` con la sesión guardada del hilo cuando puede reanudarse.
///
/// Solo Claude reanuda (`--resume`), solo con una sesión guardada del mismo
/// tipo y solo si la configuración no trae ya un `reanudar` explícito. ACP
/// siempre arranca una sesión nueva.
fn config_con_sesion_guardada(
    config: ConfigAgente,
    guardada: Option<SesionGuardada>,
) -> ConfigAgente {
    match (config, guardada) {
        (ConfigAgente::Claude(mut c), Some(g))
            if c.reanudar.is_none() && g.tipo == TIPO_SESION_CLAUDE =>
        {
            c.reanudar = Some(g.session_id);
            ConfigAgente::Claude(c)
        }
        (config, _) => config,
    }
}

/// Comprueba que el hilo exista y no tenga un turno activo; devuelve su proveedor.
fn validar_hilo(almacen: &Mutex<Almacen>, hilo: HiloId) -> Result<String, ErrorMotor> {
    con_almacen(almacen, |a| {
        let Some(h) = a.estado().hilo(hilo) else {
            return Err(ErrorDecision::HiloNoExiste(hilo).into());
        };
        if a.estado().turno_activo(hilo).is_some() {
            return Err(ErrorMotor::EstadoInvalido(format!(
                "el hilo {hilo} ya tiene un turno activo"
            )));
        }
        Ok(h.proveedor.clone())
    })
}

/// Instante de reinicio absoluto de una lectura: el reportado o `ahora + reintento`.
fn reinicio_de(lectura: &LecturaCuota, ahora: Instante) -> Option<Instante> {
    lectura.reinicio_ms.map(Instante).or_else(|| {
        lectura.reintentar_en_ms.map(|ms| {
            Instante(
                ahora
                    .0
                    .saturating_add(i64::try_from(ms).unwrap_or(i64::MAX)),
            )
        })
    })
}

impl MotorHilo {
    fn nuevo(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        proveedor: String,
        sesion: SesionAgente,
        config_base: Option<ConfigAgente>,
    ) -> Self {
        let tipo_sesion = match &config_base {
            Some(config) => tipo_de_config(config),
            // Sin configuración, el tipo lo da la propia sesión.
            None if sesion.es_claude() => TIPO_SESION_CLAUDE,
            None => TIPO_SESION_ACP,
        };
        // Lo ya guardado evita reescribir el mismo id; un fallo al leer solo
        // provoca una escritura de más.
        let sesion_guardada = con_almacen(&almacen, |a| Ok(a.sesion_de_hilo(hilo)?))
            .ok()
            .flatten()
            .filter(|g| g.tipo == tipo_sesion)
            .map(|g| g.session_id);
        let mut motor = Self {
            almacen,
            hilo,
            proveedor,
            sesion: EstadoSesion::Activa(Box::new(sesion)),
            config_base,
            ultimo_session_id: None,
            tipo_sesion,
            sesion_guardada,
            fallo_guardado_avisado: false,
            ultima_actividad: Instant::now(),
            turno: None,
            bufer_texto: String::new(),
            a_agente: HashMap::new(),
            a_dominio: HashMap::new(),
            aprobaciones_en_espera: VecDeque::new(),
            max_en_espera: MAX_APROBACIONES_EN_ESPERA,
            salida: VecDeque::new(),
        };
        motor.guardar_sesion();
        motor
    }

    /// Guarda en el almacén el identificador de la sesión activa si es nuevo
    /// o cambió. Un fallo al guardar se ignora: no debe romper el turno y se
    /// reintenta en la siguiente ocasión.
    fn guardar_sesion(&mut self) {
        let Some(id) = self.sesion_ref().and_then(|s| s.session_id()) else {
            return;
        };
        if self.sesion_guardada.as_deref() == Some(id) {
            return;
        }
        let id = id.to_owned();
        let (hilo, tipo) = (self.hilo, self.tipo_sesion);
        let guardado = con_almacen(&self.almacen, |a| {
            Ok(a.guardar_sesion_hilo(hilo, tipo, &id, Instante::ahora())?)
        });
        match guardado {
            Ok(()) => self.sesion_guardada = Some(id),
            Err(e) if !self.fallo_guardado_avisado => {
                self.fallo_guardado_avisado = true;
                eprintln!("no se pudo guardar la sesión del hilo {hilo}: {e}");
            }
            Err(_) => {}
        }
    }

    /// Ajusta cuántas solicitudes de aprobación puede retener el motor en
    /// espera mientras otra sigue pendiente (por defecto
    /// `MAX_APROBACIONES_EN_ESPERA`, que es también el valor máximo). Las que
    /// superan el tope se deniegan y se informan como rechazadas.
    pub fn con_max_aprobaciones_en_espera(mut self, maximo: usize) -> Self {
        self.max_en_espera = maximo.min(MAX_APROBACIONES_EN_ESPERA);
        self
    }

    /// Crea un hilo nuevo en el almacén e inicia su sesión de agente.
    pub async fn crear_e_iniciar(
        almacen: Arc<Mutex<Almacen>>,
        proyecto: ProyectoId,
        titulo: impl Into<String>,
        proveedor: impl Into<String>,
        config: ConfigAgente,
    ) -> Result<Self, ErrorMotor> {
        let titulo = titulo.into();
        let proveedor = proveedor.into();
        con_almacen(&almacen, |a| {
            if a.estado().proyecto(proyecto).is_none() {
                return Err(ErrorDecision::ProyectoNoExiste(proyecto).into());
            }
            if titulo.trim().is_empty() {
                return Err(ErrorDecision::NombreVacio { campo: "titulo" }.into());
            }
            if proveedor.trim().is_empty() {
                return Err(ErrorDecision::NombreVacio { campo: "proveedor" }.into());
            }
            Ok(())
        })?;

        let mut sesion = SesionAgente::iniciar(config.clone()).await?;
        let hilo = HiloId::nuevo();
        let creado = con_almacen(&almacen, |a| {
            a.ejecutar(
                Comando::CrearHilo {
                    id: hilo,
                    proyecto,
                    titulo,
                    proveedor: proveedor.clone(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        });
        if let Err(e) = creado {
            let _ = sesion.cancelar().await;
            return Err(e);
        }
        Ok(Self::nuevo(almacen, hilo, proveedor, sesion, Some(config)))
    }

    /// Inicia una sesión de agente vinculada a un hilo ya existente en el almacén.
    ///
    /// Con Claude y sin `reanudar` explícito, continúa la sesión del CLI
    /// guardada para el hilo (`--resume`); ACP siempre arranca una nueva.
    pub async fn iniciar(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        config: ConfigAgente,
    ) -> Result<Self, ErrorMotor> {
        validar_hilo(&almacen, hilo)?;
        let guardada = con_almacen(&almacen, |a| Ok(a.sesion_de_hilo(hilo)?))?;
        let config = config_con_sesion_guardada(config, guardada);
        let mut sesion = SesionAgente::iniciar(config.clone()).await?;
        // El hilo pudo cambiar mientras arrancaba el subproceso.
        let proveedor = match validar_hilo(&almacen, hilo) {
            Ok(p) => p,
            Err(e) => {
                let _ = sesion.cancelar().await;
                return Err(e);
            }
        };
        Ok(Self::nuevo(almacen, hilo, proveedor, sesion, Some(config)))
    }

    /// Vincula una `SesionAgente` ya iniciada a un hilo existente en el almacén.
    pub fn desde_sesion(
        almacen: Arc<Mutex<Almacen>>,
        hilo: HiloId,
        sesion: SesionAgente,
    ) -> Result<Self, ErrorMotor> {
        let proveedor = validar_hilo(&almacen, hilo)?;
        Ok(Self::nuevo(almacen, hilo, proveedor, sesion, None))
    }

    /// Registra el mensaje del usuario, inicia el turno en el almacén y lo envía a la sesión.
    ///
    /// Si la sesión está pausada por inactividad, antes la relanza reanudando
    /// la sesión previa cuando el proveedor lo admite (`--resume` en Claude
    /// Code); en otro caso devuelve `ErrorMotor::EstadoInvalido`.
    pub async fn enviar_mensaje(
        &mut self,
        contenido: impl Into<String>,
    ) -> Result<TurnoId, ErrorMotor> {
        let contenido = contenido.into();
        if matches!(self.sesion, EstadoSesion::PausadaPorInactividad) {
            self.reanudar(&contenido).await?;
        }
        let hilo = self.hilo;
        let turno = TurnoId::nuevo();
        let sesion_ocupada = self.sesion_ref().is_some_and(|s| s.turno_activo());
        let turno_local = self.turno.is_some();
        con_almacen(&self.almacen, |a| {
            if turno_local || a.estado().turno_activo(hilo).is_some() {
                return Err(ErrorDecision::TurnoActivoEnHilo(hilo).into());
            }
            if sesion_ocupada {
                return Err(ErrorMotor::EstadoInvalido(
                    "la sesión aún no terminó el turno anterior".to_owned(),
                ));
            }
            // Mensaje y turno se confirman juntos: nunca queda un mensaje sin turno.
            a.ejecutar_varios(
                &[
                    Comando::EnviarMensajeUsuario {
                        id: MensajeId::nuevo(),
                        hilo,
                        contenido: contenido.clone(),
                    },
                    Comando::IniciarTurno { id: turno, hilo },
                ],
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        self.turno = Some(turno);

        let envio = match &mut self.sesion {
            EstadoSesion::Activa(sesion) => sesion
                .enviar_mensaje(contenido, ModoEnvio::Seguir)
                .await
                .map_err(ErrorMotor::Agente),
            EstadoSesion::PausadaPorInactividad => Err(error_pausada()),
        };
        if let Err(e) = envio {
            // Si el cierre falla, el turno sigue activo y se informa ese error.
            self.cerrar_turno(Cierre::Fallo)?;
            return Err(e);
        }
        self.ultima_actividad = Instant::now();
        Ok(turno)
    }

    /// Relanza la sesión pausada por inactividad reanudando la sesión previa.
    ///
    /// Valida el hilo y el contenido sin mutar el almacén antes de lanzar el
    /// subproceso; el lock del almacén nunca se retiene durante el arranque.
    async fn reanudar(&mut self, contenido: &str) -> Result<(), ErrorMotor> {
        let hilo = self.hilo;
        let turno_local = self.turno.is_some();
        con_almacen(&self.almacen, |a| {
            if turno_local || a.estado().turno_activo(hilo).is_some() {
                return Err(ErrorDecision::TurnoActivoEnHilo(hilo).into());
            }
            decidir(
                a.estado(),
                &Comando::EnviarMensajeUsuario {
                    id: MensajeId::nuevo(),
                    hilo,
                    contenido: contenido.to_owned(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        let config = match &self.config_base {
            Some(ConfigAgente::Claude(base)) => {
                let mut c = base.clone();
                c.reanudar = self.ultimo_session_id.clone().or(c.reanudar);
                ConfigAgente::Claude(c)
            }
            Some(ConfigAgente::Acp(_)) => {
                return Err(ErrorMotor::EstadoInvalido(
                    "el proveedor ACP no admite reanudar la sesión pausada por inactividad"
                        .to_owned(),
                ));
            }
            None => {
                return Err(ErrorMotor::EstadoInvalido(
                    "sin configuración para relanzar la sesión pausada por inactividad".to_owned(),
                ));
            }
        };
        let sesion = SesionAgente::iniciar(config).await?;
        self.sesion = EstadoSesion::Activa(Box::new(sesion));
        self.ultima_actividad = Instant::now();
        self.guardar_sesion();
        Ok(())
    }

    /// Cierra el subproceso si lleva al menos `plazo` sin actividad y está en
    /// el límite de un turno (usa `PLAZO_INACTIVIDAD_DEFECTO` si es `None`).
    ///
    /// Se invoca bajo demanda: el motor no arranca temporizadores propios.
    pub async fn cerrar_si_inactivo(
        &mut self,
        plazo: Option<Duration>,
    ) -> Result<Option<Terminacion>, ErrorMotor> {
        self.cerrar_si_inactivo_en(Instant::now(), plazo.unwrap_or(PLAZO_INACTIVIDAD_DEFECTO))
            .await
    }

    /// Igual que `cerrar_si_inactivo`, tomando `ahora` como instante actual.
    ///
    /// Devuelve `Ok(None)` sin tocar el subproceso si ya está pausado, si hay
    /// un turno, aprobaciones (también en espera), seguimientos, texto sin
    /// volcar o eventos pendientes, o si no
    /// venció el plazo. Rechaza plazos menores que `PLAZO_INACTIVIDAD_MINIMO`.
    pub async fn cerrar_si_inactivo_en(
        &mut self,
        ahora: Instant,
        plazo: Duration,
    ) -> Result<Option<Terminacion>, ErrorMotor> {
        if plazo < PLAZO_INACTIVIDAD_MINIMO {
            return Err(ErrorMotor::EstadoInvalido(format!(
                "el plazo de inactividad debe ser de al menos {} s",
                PLAZO_INACTIVIDAD_MINIMO.as_secs()
            )));
        }
        let ocupada = match &self.sesion {
            EstadoSesion::Activa(s) => {
                s.turno_activo()
                    || s.aprobaciones_pendientes() > 0
                    || s.pendientes_seguimiento() > 0
            }
            EstadoSesion::PausadaPorInactividad => return Ok(None),
        };
        if ocupada
            || self.turno.is_some()
            || self.aprobaciones_pendientes() > 0
            || !self.bufer_texto.is_empty()
            || !self.salida.is_empty()
            || ahora.saturating_duration_since(self.ultima_actividad) < plazo
        {
            return Ok(None);
        }
        let id = self.session_id().map(str::to_owned);
        self.ultimo_session_id = id;
        let estado = std::mem::replace(&mut self.sesion, EstadoSesion::PausadaPorInactividad);
        let EstadoSesion::Activa(mut sesion) = estado else {
            return Ok(None);
        };
        // Cierre amable por EOF y, si no responde, terminación del árbol. Al
        // soltar la sesión el árbol muere aunque la cancelación falle.
        let terminacion = sesion.cancelar().await;
        drop(sesion);
        Ok(Some(terminacion?))
    }

    /// Lee el siguiente evento de la sesión, lo aplica en el almacén y lo entrega al llamador.
    pub async fn siguiente_evento(&mut self) -> Result<Option<EventoMotor>, ErrorMotor> {
        loop {
            self.esperar_salida().await;
            match self.procesar_salida().await? {
                Avance::Evento(ev) => return Ok(Some(ev)),
                Avance::Fin => return Ok(None),
                Avance::SinEvento => {}
            }
        }
    }

    /// Espera hasta que haya salida del agente lista para
    /// [`Self::procesar_salida`]: un evento retenido, una línea leída o el fin
    /// del stdout. No consume nada y se puede cancelar sin pérdida.
    pub async fn esperar_salida(&mut self) {
        if !self.salida.is_empty() {
            return;
        }
        if let EstadoSesion::Activa(sesion) = &mut self.sesion {
            sesion.esperar_evento().await;
        }
    }

    /// Procesa como mucho una unidad de salida ya disponible y la aplica en el
    /// almacén. Puede esperar escrituras al agente, pero no salida nueva si
    /// antes se esperó con [`Self::esperar_salida`].
    pub async fn procesar_salida(&mut self) -> Result<Avance, ErrorMotor> {
        if let Some(ev) = self.salida.pop_front() {
            return Ok(Avance::Evento(ev));
        }
        let EstadoSesion::Activa(sesion) = &mut self.sesion else {
            return Ok(Avance::Fin);
        };
        match sesion.paso().await {
            Ok(PasoAgente::Evento(ev)) => {
                self.ultima_actividad = Instant::now();
                self.guardar_sesion();
                self.procesar(ev).await.map(Avance::Evento)
            }
            Ok(PasoAgente::SinEvento) => {
                self.ultima_actividad = Instant::now();
                self.guardar_sesion();
                Ok(Avance::SinEvento)
            }
            Ok(PasoAgente::Fin) => match self.turno {
                Some(turno) => {
                    self.cerrar_turno(Cierre::Fallo)?;
                    Ok(Avance::Evento(EventoMotor::TurnoAbortadoPorCaida { turno }))
                }
                None => Ok(Avance::Fin),
            },
            Err(e) => {
                if self.turno.is_some() {
                    self.cerrar_turno(Cierre::Fallo)?;
                }
                Err(ErrorMotor::Agente(e))
            }
        }
    }

    /// Aplica un evento del agente al almacén y devuelve el evento a entregar.
    async fn procesar(&mut self, evento: EventoAgente) -> Result<EventoMotor, ErrorMotor> {
        // La cuota es del proveedor, no del turno: se registra haya turno o no.
        if let EventoAgente::Cuota(lectura) = evento {
            return self.registrar_cuota(&lectura);
        }
        let Some(turno) = self.turno else {
            return Ok(EventoMotor::Agente(evento));
        };
        match evento {
            EventoAgente::TextoParcial { ref texto } => {
                self.bufer_texto.push_str(texto);
                if self.bufer_texto.len() > MAX_BYTES_BUFER_TEXTO {
                    self.volcar_bufer_excedido(turno).await?;
                }
            }
            EventoAgente::MensajeCompleto { ref texto } => {
                let mut nuevo = texto.clone();
                let res = con_almacen(&self.almacen, |a| {
                    volcar_texto(a, turno, &mut self.bufer_texto)?;
                    if self.bufer_texto.is_empty() {
                        volcar_texto(a, turno, &mut nuevo)?;
                    }
                    Ok(())
                });
                // Lo que no pudo persistirse (turno sin correr o fallo del
                // almacén) se conserva en el búfer.
                self.bufer_texto.push_str(&nuevo);
                res?;
            }
            EventoAgente::SolicitudAprobacion {
                id,
                herramienta,
                descripcion,
                opciones,
            } => {
                let solicitud = SolicitudEnEspera {
                    id,
                    herramienta,
                    descripcion,
                    opciones,
                };
                if !self.a_agente.is_empty() {
                    if self.aprobaciones_en_espera.len() >= self.max_en_espera {
                        return Ok(self.rechazar_por_exceso(solicitud).await);
                    }
                    let reenviado = EventoAgente::SolicitudAprobacion {
                        id: solicitud.id.clone(),
                        herramienta: solicitud.herramienta.clone(),
                        descripcion: solicitud.descripcion.clone(),
                        opciones: solicitud.opciones,
                    };
                    self.aprobaciones_en_espera.push_back(solicitud);
                    return Ok(EventoMotor::Agente(reenviado));
                }
                return self.registrar_aprobacion(turno, solicitud);
            }
            EventoAgente::FinTurno {
                ref razon,
                ref mensaje_error,
            } => {
                let cierre = match razon {
                    RazonFinTurno::Completado => Cierre::Exito,
                    RazonFinTurno::Cancelado => Cierre::Cancelado,
                    _ => Cierre::Fallo,
                };
                let estado = self.cerrar_turno(cierre)?;
                return Ok(EventoMotor::TurnoFinalizado {
                    turno,
                    estado,
                    razon: razon.clone(),
                    mensaje_error: mensaje_error.clone(),
                });
            }
            _ => {}
        }
        Ok(EventoMotor::Agente(evento))
    }

    /// Registra la lectura de cuota y encola el aviso si el almacén lo decidió.
    fn registrar_cuota(&mut self, lectura: &LecturaCuota) -> Result<EventoMotor, ErrorMotor> {
        let ahora = Instante::ahora();
        let comando = Comando::ActualizarCuota {
            proveedor: self.proveedor.clone(),
            usado_pct: lectura.usado_pct,
            ventana: lectura.ventana.clone(),
            reinicio: reinicio_de(lectura, ahora),
            agotada: lectura.agotada,
            costo_usd: lectura.costo_usd,
        };
        let confirmados = con_almacen(&self.almacen, |a| Ok(a.ejecutar(comando, ahora)?))?;
        let mut actualizada = None;
        for confirmado in confirmados {
            match confirmado.evento {
                Evento::CuotaActualizada { cuota } => actualizada = Some(cuota),
                Evento::AvisoCuota { cuota, umbral_pct } => {
                    self.salida
                        .push_back(EventoMotor::AvisoCuota { cuota, umbral_pct });
                }
                _ => {}
            }
        }
        let cuota = actualizada.ok_or_else(|| {
            ErrorMotor::EstadoInvalido("la lectura de cuota no quedó registrada".to_owned())
        })?;
        Ok(EventoMotor::CuotaActualizada { cuota })
    }

    /// Persiste el texto acumulado que superó `MAX_BYTES_BUFER_TEXTO`.
    ///
    /// Si el turno no admite texto ahora (espera una aprobación), falla cerrado:
    /// interrumpe la sesión (best effort), cierra el turno como fallido y
    /// devuelve un error.
    async fn volcar_bufer_excedido(&mut self, turno: TurnoId) -> Result<(), ErrorMotor> {
        con_almacen(&self.almacen, |a| {
            volcar_texto(a, turno, &mut self.bufer_texto)
        })?;
        if self.bufer_texto.len() <= MAX_BYTES_BUFER_TEXTO {
            return Ok(());
        }
        let bytes = self.bufer_texto.len();
        if let EstadoSesion::Activa(sesion) = &mut self.sesion {
            let _ = sesion.interrumpir_turno().await;
        }
        self.cerrar_turno(Cierre::Fallo)?;
        Err(ErrorMotor::EstadoInvalido(format!(
            "el texto del asistente sin persistir excede el máximo ({bytes} bytes; máximo {MAX_BYTES_BUFER_TEXTO})"
        )))
    }

    /// Deniega (best effort) una solicitud que no cabe en espera y la informa
    /// como rechazada, sin registrarla.
    async fn rechazar_por_exceso(&mut self, solicitud: SolicitudEnEspera) -> EventoMotor {
        let motivo = format!(
            "demasiadas aprobaciones en espera (máximo {})",
            self.max_en_espera
        );
        if let EstadoSesion::Activa(sesion) = &mut self.sesion {
            let _ = sesion
                .responder_aprobacion(
                    &solicitud.id,
                    DecisionAgente::Denegar {
                        mensaje: Some(motivo.clone()),
                    },
                )
                .await;
        }
        EventoMotor::Agente(EventoAgente::AprobacionRechazada {
            herramienta: solicitud.herramienta,
            descripcion: solicitud.descripcion,
            motivo,
        })
    }

    /// Registra `PedirAprobacion` y guarda el mapeo entre ambos identificadores.
    fn registrar_aprobacion(
        &mut self,
        turno: TurnoId,
        solicitud: SolicitudEnEspera,
    ) -> Result<EventoMotor, ErrorMotor> {
        let descripcion = if !solicitud.descripcion.trim().is_empty() {
            solicitud.descripcion.clone()
        } else if !solicitud.herramienta.trim().is_empty() {
            solicitud.herramienta.clone()
        } else {
            "solicitud de aprobación".to_owned()
        };
        let aprobacion = AprobacionId::nuevo();
        con_almacen(&self.almacen, |a| {
            volcar_texto(a, turno, &mut self.bufer_texto)?;
            a.ejecutar(
                Comando::PedirAprobacion {
                    id: aprobacion,
                    turno,
                    descripcion: descripcion.clone(),
                },
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        self.a_agente.insert(aprobacion, solicitud.id.clone());
        self.a_dominio.insert(solicitud.id, aprobacion);
        Ok(EventoMotor::AprobacionSolicitada {
            aprobacion,
            turno,
            herramienta: solicitud.herramienta,
            descripcion,
            opciones: solicitud.opciones,
        })
    }

    /// Responde a una solicitud de aprobación pendiente y la resuelve en el almacén.
    pub async fn resolver_aprobacion(
        &mut self,
        aprobacion: AprobacionId,
        decision: DecisionAgente,
    ) -> Result<(), ErrorMotor> {
        let Some(id_agente) = self.a_agente.get(&aprobacion).cloned() else {
            let hilo = self.hilo;
            return con_almacen(&self.almacen, |a| {
                // En memoria solo quedan las pendientes; las decididas se buscan en SQLite.
                let estado = match a.estado().aprobacion(aprobacion) {
                    Some(x) => Some(x.estado),
                    None => estado_aprobacion_persistida(a, hilo, aprobacion)?,
                };
                match estado {
                    None => Err(ErrorDecision::AprobacionNoExiste(aprobacion).into()),
                    Some(EstadoAprobacion::Pendiente) => Err(ErrorMotor::EstadoInvalido(format!(
                        "la aprobación {aprobacion} no está gestionada por este motor"
                    ))),
                    Some(_) => Err(ErrorDecision::AprobacionYaResuelta(aprobacion).into()),
                }
            });
        };
        let aprobada = match &decision {
            DecisionAgente::Permitir | DecisionAgente::PermitirSiempre => true,
            DecisionAgente::Denegar { .. } => false,
        };
        // Si la sesión rechaza la opción, la solicitud queda intacta para reintentar.
        self.sesion_mut()?
            .responder_aprobacion(&id_agente, decision)
            .await?;
        self.ultima_actividad = Instant::now();

        con_almacen(&self.almacen, |a| {
            a.ejecutar(
                Comando::ResolverAprobacion {
                    id: aprobacion,
                    aprobada,
                },
                Instante::ahora(),
            )?;
            Ok(())
        })?;
        self.a_agente.remove(&aprobacion);
        self.a_dominio.remove(&id_agente);

        if let (Some(turno), Some(siguiente)) =
            (self.turno, self.aprobaciones_en_espera.pop_front())
        {
            let ev = self.registrar_aprobacion(turno, siguiente)?;
            self.salida.push_back(ev);
        }
        Ok(())
    }

    /// Interrumpe el turno activo en la sesión y cancela el turno en el almacén.
    pub async fn interrumpir_turno(&mut self) -> Result<(), ErrorMotor> {
        if self.turno.is_none() {
            return Err(ErrorMotor::EstadoInvalido(
                "no hay un turno activo que interrumpir".to_owned(),
            ));
        }
        self.sesion_mut()?.interrumpir_turno().await?;
        self.ultima_actividad = Instant::now();
        self.cerrar_turno(Cierre::Cancelado)?;
        Ok(())
    }

    /// Cancela forzosamente la sesión y cualquier turno activo en el almacén.
    pub async fn cancelar(&mut self) -> Result<Terminacion, ErrorMotor> {
        let terminacion = self.sesion_mut()?.cancelar().await;
        let cierre = self.cerrar_si_activo();
        let terminacion = terminacion?;
        cierre?;
        Ok(terminacion)
    }

    /// Cierra ordenadamente la sesión asegurando que no queden turnos colgados.
    pub async fn cerrar(&mut self) -> Result<Terminacion, ErrorMotor> {
        let terminacion = self.sesion_mut()?.cerrar().await;
        let cierre = self.cerrar_si_activo();
        let terminacion = terminacion?;
        cierre?;
        Ok(terminacion)
    }

    fn cerrar_si_activo(&mut self) -> Result<(), ErrorMotor> {
        if self.turno.is_some() {
            self.cerrar_turno(Cierre::Cancelado)?;
        }
        Ok(())
    }

    /// Cierra el turno activo en el almacén.
    ///
    /// El estado local solo se limpia cuando el cierre queda confirmado; si el
    /// almacén falla, el turno sigue activo y, si el fallo es transitorio, la
    /// operación puede reintentarse. Un mutex envenenado no se recupera.
    fn cerrar_turno(&mut self, cierre: Cierre) -> Result<EstadoTurno, ErrorMotor> {
        let Some(turno) = self.turno else {
            return Err(ErrorMotor::EstadoInvalido(
                "no hay un turno activo".to_owned(),
            ));
        };
        let aprobaciones: Vec<AprobacionId> = self.a_agente.keys().copied().collect();
        let hilo = self.hilo;

        let estado = con_almacen(&self.almacen, |a| {
            let ahora = Instante::ahora();
            // Con aprobaciones pendientes el turno no admite texto ni cierre exitoso.
            for id in aprobaciones {
                let pendiente = a.estado().aprobacion(id).map(|x| x.estado)
                    == Some(EstadoAprobacion::Pendiente);
                if pendiente {
                    a.ejecutar(
                        Comando::ResolverAprobacion {
                            id,
                            aprobada: false,
                        },
                        ahora,
                    )?;
                }
            }
            volcar_texto(a, turno, &mut self.bufer_texto)?;
            let comando = match cierre {
                Cierre::Exito => Comando::TerminarTurno { turno, exito: true },
                Cierre::Fallo => Comando::TerminarTurno {
                    turno,
                    exito: false,
                },
                Cierre::Cancelado => Comando::CancelarTurno { turno },
            };
            a.ejecutar(comando, ahora)?;
            // Un turno cerrado ya no vive en memoria: el estado final se lee de SQLite.
            a.turnos_de_hilo(hilo)?
                .into_iter()
                .find(|t| t.id == turno)
                .map(|t| t.estado)
                .ok_or_else(|| ErrorMotor::EstadoInvalido(format!("el turno {turno} no existe")))
        })?;

        self.turno = None;
        self.bufer_texto.clear();
        self.a_agente.clear();
        self.a_dominio.clear();
        self.aprobaciones_en_espera.clear();
        self.salida
            .retain(|ev| !matches!(ev, EventoMotor::AprobacionSolicitada { .. }));
        self.guardar_sesion();
        Ok(estado)
    }

    /// Identificador del hilo gestionado por este motor.
    pub fn hilo_id(&self) -> HiloId {
        self.hilo
    }

    /// Identificador del turno activo gestionado por el motor, si existe.
    pub fn turno_activo(&self) -> Option<TurnoId> {
        self.turno
    }

    /// Identificador de sesión reportado por el proveedor, si ya está disponible.
    ///
    /// Con la sesión pausada por inactividad devuelve el último conocido.
    pub fn session_id(&self) -> Option<&str> {
        let actual = self.sesion_ref().and_then(|s| s.session_id());
        actual.or(self.ultimo_session_id.as_deref())
    }

    /// Instante de la última actividad registrada en el motor.
    pub fn ultima_actividad(&self) -> Instant {
        self.ultima_actividad
    }

    /// Indica si el subproceso del agente sigue en marcha (no pausado por inactividad).
    pub fn sesion_activa(&self) -> bool {
        matches!(self.sesion, EstadoSesion::Activa(_))
    }

    /// Memoria actual del subproceso del agente; `None` si está cerrado,
    /// pausado por inactividad o la plataforma no permite medirla.
    pub fn memoria(&self) -> Option<MemoriaProceso> {
        self.sesion_ref().and_then(|s| s.memoria())
    }

    fn sesion_ref(&self) -> Option<&SesionAgente> {
        match &self.sesion {
            EstadoSesion::Activa(s) => Some(s),
            EstadoSesion::PausadaPorInactividad => None,
        }
    }

    fn sesion_mut(&mut self) -> Result<&mut SesionAgente, ErrorMotor> {
        match &mut self.sesion {
            EstadoSesion::Activa(s) => Ok(s),
            EstadoSesion::PausadaPorInactividad => Err(error_pausada()),
        }
    }

    /// Cantidad de aprobaciones pendientes conocidas por el motor.
    pub fn aprobaciones_pendientes(&self) -> usize {
        self.a_agente.len() + self.aprobaciones_en_espera.len()
    }
}

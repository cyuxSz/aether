//! Ciclo de vida de una sesión ACP sobre `aether-procesos`.

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::Duration;

use aether_procesos::{Linea, Proceso, Spec, Terminacion};
use serde_json::{Value, json};

use crate::{EstadoEnvio, ModoEnvio};

use super::ErrorAcp;
use super::protocolo::{
    BloqueContenido, CODIGO_ERROR_TRANSPORTE, DecisionPermiso, DetalleActualizacion, ErrorRpc,
    EventoAcp, IdRpc, InfoInicializacion, InfoSesionNueva, MAX_BYTES_PROMPT, MensajeRpc,
    PROMPT_CONTINUACION, RazonParada, ResultadoTurno, SolicitudPermiso, TipoErrorTransporte,
    VERSION_PROTOCOLO, clasificar_error_transporte, codificar_cancelacion,
    codificar_error_metodo_no_encontrado, codificar_inicializacion, codificar_nueva_sesion,
    codificar_prompt, codificar_respuesta_permiso, decodificar_respuesta_inicializacion,
    decodificar_respuesta_nueva_sesion, decodificar_respuesta_prompt, decodificar_valor,
    id_desde_valor, texto_visible_multilinea,
};

/// Plazo por defecto para cada respuesta del handshake.
pub const PLAZO_HANDSHAKE_POR_DEFECTO: Duration = Duration::from_secs(45);

/// Límite de mensajes encolados localmente en espera del fin de turno.
pub const MAX_COLA_SEGUIMIENTO: usize = 16;

/// Límite de solicitudes de aprobación pendientes simultáneas.
pub const MAX_APROBACIONES_PENDIENTES: usize = 64;

/// Tamaño máximo, en bytes serializados, de la carga de una aprobación pendiente.
pub const MAX_BYTES_ENTRADA_APROBACION: usize = 1024 * 1024;

/// Límite de eventos almacenados en búfer durante el handshake inicial.
pub const MAX_EVENTOS_HANDSHAKE: usize = 128;

/// Límite de bytes acumulados en el búfer del handshake inicial.
pub const MAX_BYTES_HANDSHAKE: usize = 4 * 1024 * 1024;

/// Límite de peticiones JSON-RPC propias en vuelo simultáneamente.
pub const MAX_PETICIONES_PENDIENTES: usize = 64;

/// Agente ACP oficial soportado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgenteAcp {
    OpenCode,
    Antigravity,
}

impl AgenteAcp {
    /// Nombre del ejecutable oficial en `PATH`.
    pub fn programa_por_defecto(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            Self::Antigravity => "agy",
        }
    }
}

/// Configuración para iniciar una sesión ACP sobre stdio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigAcp {
    /// Agente ACP objetivo (`OpenCode` o `Antigravity`).
    pub agente: AgenteAcp,
    /// Ejecutable a invocar (por defecto `"opencode"` o `"agy"` según `agente`).
    pub programa: OsString,
    /// Directorio de trabajo del subproceso y valor `cwd` enviado en `session/new`.
    pub cwd: Option<PathBuf>,
    /// Variables de entorno adicionales sobre la lista blanca del runner.
    pub env: Vec<(OsString, OsString)>,
    /// Plazo de cierre amable antes de matar el árbol al cancelar.
    pub plazo_amable: Option<Duration>,
    /// Plazo máximo para cada respuesta del handshake (`initialize` y `session/new`).
    pub plazo_handshake: Duration,
    /// Tope opcional del heap de V8 en MiB (`NODE_OPTIONS=--max-old-space-size`).
    /// `None` no modifica `NODE_OPTIONS`; `Some(0)` se rechaza.
    pub max_old_space_mb: Option<u32>,
}

impl ConfigAcp {
    /// Crea la configuración por defecto para el agente indicado.
    pub fn con_agente(agente: AgenteAcp) -> Self {
        Self {
            agente,
            programa: OsString::from(agente.programa_por_defecto()),
            cwd: None,
            env: Vec::new(),
            plazo_amable: None,
            plazo_handshake: PLAZO_HANDSHAKE_POR_DEFECTO,
            max_old_space_mb: None,
        }
    }

    /// Crea la configuración por defecto para OpenCode (`opencode acp`).
    pub fn opencode() -> Self {
        Self::con_agente(AgenteAcp::OpenCode)
    }

    /// Crea la configuración por defecto para Antigravity (`agy acp`).
    pub fn antigravity() -> Self {
        Self::con_agente(AgenteAcp::Antigravity)
    }

    /// Valida y construye la lista fija de argumentos del binario oficial.
    ///
    /// Siempre es `["acp"]`: no admite argumentos adicionales ni flags de permisos.
    pub fn argumentos(&self) -> Result<Vec<String>, ErrorAcp> {
        self.validar()?;
        Ok(vec!["acp".to_owned()])
    }

    fn validar(&self) -> Result<(), ErrorAcp> {
        let invalida = |msg: String| Err(ErrorAcp::ConfiguracionInvalida(msg));
        if self.programa.is_empty() {
            return invalida("programa vacío".to_owned());
        }
        if self.programa.to_string_lossy().contains('\0') {
            return invalida("programa con carácter nulo".to_owned());
        }
        if let Some(cwd) = &self.cwd {
            let texto = cwd.to_string_lossy();
            if texto.is_empty() || texto.contains('\0') {
                return invalida("cwd vacío o con carácter nulo".to_owned());
            }
            if !cwd.is_absolute() {
                return invalida("cwd debe ser una ruta absoluta".to_owned());
            }
        }
        for (clave, valor) in &self.env {
            validar_env(clave, valor)?;
        }
        if self.max_old_space_mb == Some(0) {
            return invalida("max_old_space_mb debe ser mayor que 0".to_owned());
        }
        Ok(())
    }

    /// Directorio de trabajo efectivo enviado en `session/new`.
    fn cwd_efectivo(&self) -> Result<String, ErrorAcp> {
        let ruta = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir()?,
        };
        ruta.to_str()
            .map(str::to_owned)
            .ok_or_else(|| ErrorAcp::ConfiguracionInvalida("cwd no es UTF-8 válido".to_owned()))
    }
}

fn validar_env(clave: &OsStr, valor: &OsStr) -> Result<(), ErrorAcp> {
    let clave_txt = clave.to_string_lossy();
    if clave_txt.is_empty() || clave_txt.contains(['=', '\0']) {
        return Err(ErrorAcp::ConfiguracionInvalida(
            "nombre de variable de entorno inválido".to_owned(),
        ));
    }
    if valor.to_string_lossy().contains('\0') {
        return Err(ErrorAcp::ConfiguracionInvalida(format!(
            "valor de variable de entorno inválido para {clave_txt:?}"
        )));
    }
    Ok(())
}

/// Valida `config` y construye el `Spec` listo para `aether_procesos::lanzar`.
///
/// El hijo recibe solo la lista blanca de entorno del runner más las
/// variables explícitas de `config.env`.
pub fn construir_spec(config: &ConfigAcp) -> Result<Spec, ErrorAcp> {
    let args = config.argumentos()?;
    let mut spec = Spec::new(&config.programa).args(args);
    if let Some(cwd) = &config.cwd {
        spec = spec.cwd(cwd);
    }
    for (clave, valor) in &config.env {
        spec = spec.env(clave, valor);
    }
    spec = crate::aplicar_max_old_space(&config.env, config.max_old_space_mb, spec);
    if let Some(plazo) = config.plazo_amable {
        spec = spec.plazo_amable(plazo);
    }
    Ok(spec)
}

/// Petición propia pendiente de respuesta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TipoPeticion {
    Inicializar,
    NuevaSesion,
    Prompt,
}

/// Solicitud de permiso del agente pendiente de decisión.
struct AprobacionPendiente {
    id: IdRpc,
    opciones: Vec<String>,
}

fn registrar_peticion(
    peticiones: &mut HashMap<IdRpc, TipoPeticion>,
    id: IdRpc,
    tipo: TipoPeticion,
) -> Result<(), ErrorAcp> {
    if peticiones.len() >= MAX_PETICIONES_PENDIENTES {
        return Err(ErrorAcp::Protocolo(
            "demasiadas peticiones propias pendientes".to_owned(),
        ));
    }
    peticiones.insert(id, tipo);
    Ok(())
}

/// Búfer acotado (en eventos y en bytes) de lo recibido durante el handshake.
#[derive(Default)]
struct BufferHandshake {
    eventos: VecDeque<EventoAcp>,
    bytes: usize,
}

impl BufferHandshake {
    fn encolar(&mut self, evento: EventoAcp, bytes: usize) -> Result<(), ErrorAcp> {
        if self.eventos.len() >= MAX_EVENTOS_HANDSHAKE {
            return Err(ErrorAcp::Protocolo(
                "demasiados eventos durante el handshake".to_owned(),
            ));
        }
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_BYTES_HANDSHAKE {
            return Err(ErrorAcp::Protocolo(
                "demasiados bytes recibidos durante el handshake".to_owned(),
            ));
        }
        self.eventos.push_back(evento);
        Ok(())
    }
}

/// Espera la respuesta a la petición `id` del handshake, guardando en el
/// búfer acotado cualquier otro evento que llegue mientras tanto.
async fn esperar_respuesta(
    proceso: &mut Proceso,
    peticiones: &mut HashMap<IdRpc, TipoPeticion>,
    buffer: &mut BufferHandshake,
    metodo: &str,
) -> Result<Value, ErrorAcp> {
    loop {
        let valor = match proceso.siguiente_linea().await {
            None => {
                return Err(ErrorAcp::Protocolo(format!(
                    "el agente terminó antes de responder a {metodo}"
                )));
            }
            Some(Linea::Cruda(s)) => {
                let bytes = s.len();
                buffer.encolar(EventoAcp::LineaCruda(s), bytes)?;
                continue;
            }
            Some(Linea::Truncada { bytes }) => {
                return Err(ErrorAcp::Protocolo(format!(
                    "línea de stdout descartada por exceder el tope ({bytes} bytes)"
                )));
            }
            Some(Linea::Json(v)) => v,
        };
        let bytes = serde_json::to_vec(&valor)?.len();
        match decodificar_valor(valor)? {
            MensajeRpc::RespuestaOk { id, resultado } => {
                if peticiones.remove(&id).is_none() {
                    return Err(ErrorAcp::Protocolo(
                        "respuesta con id desconocido durante el handshake".to_owned(),
                    ));
                }
                return Ok(resultado);
            }
            MensajeRpc::RespuestaError { id, error } => {
                if peticiones.remove(&id).is_none() {
                    return Err(ErrorAcp::Protocolo(
                        "respuesta con id desconocido durante el handshake".to_owned(),
                    ));
                }
                return Err(ErrorAcp::ErrorRpc {
                    metodo: metodo.to_owned(),
                    codigo: error.codigo,
                    mensaje: error.mensaje,
                    datos: error.datos.map(Box::new),
                });
            }
            MensajeRpc::SolicitudPermiso(_) => {
                return Err(ErrorAcp::Protocolo(
                    "solicitud de permiso antes de completar el handshake".to_owned(),
                ));
            }
            MensajeRpc::PeticionNoSoportada { id, metodo, params } => {
                rechazar_peticion(proceso, &id).await?;
                buffer.encolar(EventoAcp::PeticionNoSoportada { id, metodo, params }, bytes)?;
            }
            MensajeRpc::ActualizacionSesion(a) => {
                buffer.encolar(EventoAcp::Actualizacion(a), bytes)?;
            }
            MensajeRpc::Desconocido(v) => buffer.encolar(EventoAcp::Desconocido(v), bytes)?,
        }
    }
}

async fn rechazar_peticion(proceso: &mut Proceso, id: &IdRpc) -> Result<(), ErrorAcp> {
    let error = codificar_error_metodo_no_encontrado(id, "método no soportado por el cliente")?;
    proceso.escribir_json(&error).await?;
    Ok(())
}

/// Resultado del handshake inicial.
struct Handshake {
    inicializacion: InfoInicializacion,
    info_sesion: InfoSesionNueva,
    eventos: BufferHandshake,
}

/// Espera la respuesta `metodo` del handshake acotada por `plazo`.
async fn esperar_respuesta_con_plazo(
    proceso: &mut Proceso,
    peticiones: &mut HashMap<IdRpc, TipoPeticion>,
    buffer: &mut BufferHandshake,
    metodo: &str,
    plazo: Duration,
) -> Result<Value, ErrorAcp> {
    match tokio::time::timeout(
        plazo,
        esperar_respuesta(proceso, peticiones, buffer, metodo),
    )
    .await
    {
        Ok(resultado) => resultado,
        Err(_) => Err(ErrorAcp::PlazoAgotado {
            metodo: metodo.to_owned(),
        }),
    }
}

async fn handshake(
    proceso: &mut Proceso,
    cwd: &str,
    plazo: Duration,
) -> Result<Handshake, ErrorAcp> {
    let mut peticiones = HashMap::new();
    let mut eventos = BufferHandshake::default();

    let id_init = IdRpc::Numero(1);
    let init = codificar_inicializacion(&id_init)?;
    registrar_peticion(&mut peticiones, id_init, TipoPeticion::Inicializar)?;
    proceso.escribir_json(&init).await?;
    let resultado =
        esperar_respuesta_con_plazo(proceso, &mut peticiones, &mut eventos, "initialize", plazo)
            .await?;
    let inicializacion = decodificar_respuesta_inicializacion(&resultado)?;
    if inicializacion.protocol_version != VERSION_PROTOCOLO {
        return Err(ErrorAcp::Protocolo(
            "versión de protocolo ACP no soportada".to_owned(),
        ));
    }

    let id_nueva = IdRpc::Numero(2);
    let nueva = codificar_nueva_sesion(&id_nueva, cwd)?;
    registrar_peticion(&mut peticiones, id_nueva, TipoPeticion::NuevaSesion)?;
    proceso.escribir_json(&nueva).await?;
    let resultado =
        esperar_respuesta_con_plazo(proceso, &mut peticiones, &mut eventos, "session/new", plazo)
            .await?;
    let info_sesion = decodificar_respuesta_nueva_sesion(&resultado)?;

    Ok(Handshake {
        inicializacion,
        info_sesion,
        eventos,
    })
}

/// Sesión activa de un agente ACP sobre pipes stdio.
pub struct SesionAcp {
    agente: AgenteAcp,
    proceso: Proceso,
    session_id: String,
    inicializacion: InfoInicializacion,
    info_sesion: InfoSesionNueva,
    siguiente_id: i64,
    peticiones: HashMap<IdRpc, TipoPeticion>,
    turno_activo: bool,
    turno_interrumpido: bool,
    /// Indica si el modelo produjo actividad (mensaje, pensamiento o herramienta) en el turno.
    actividad_modelo: bool,
    /// Error de transporte detectado en el intento actual, pendiente de confirmar al cerrar el turno.
    error_transporte: Option<TipoErrorTransporte>,
    /// Tipo del error de transporte original que motivó la continuación automática.
    error_transporte_original: Option<TipoErrorTransporte>,
    /// Evita enviar más de una continuación automática por turno.
    continuacion_intentada: bool,
    terminada: bool,
    cola_seguimiento: VecDeque<String>,
    aprobaciones: Vec<AprobacionPendiente>,
    eventos_handshake: VecDeque<EventoAcp>,
    /// Error de escritura ocurrido al despachar un seguimiento tras un
    /// resultado. El resultado se entrega igualmente; el error se reporta una
    /// sola vez en la siguiente operación.
    error_pendiente: Option<std::io::Error>,
}

impl SesionAcp {
    /// Lanza el proceso y completa el handshake `initialize` + `session/new`.
    ///
    /// Si el handshake falla o excede `plazo_handshake`, el proceso hijo se
    /// cancela antes de devolver el error.
    pub async fn iniciar(config: ConfigAcp) -> Result<Self, ErrorAcp> {
        let agente = config.agente;
        let spec = construir_spec(&config)?;
        let cwd = config.cwd_efectivo()?;
        let mut proceso = aether_procesos::lanzar(spec)?;
        match handshake(&mut proceso, &cwd, config.plazo_handshake).await {
            Ok(h) => Ok(Self {
                agente,
                proceso,
                session_id: h.info_sesion.session_id.clone(),
                inicializacion: h.inicializacion,
                info_sesion: h.info_sesion,
                siguiente_id: 3,
                peticiones: HashMap::new(),
                turno_activo: false,
                turno_interrumpido: false,
                actividad_modelo: false,
                error_transporte: None,
                error_transporte_original: None,
                continuacion_intentada: false,
                terminada: false,
                cola_seguimiento: VecDeque::new(),
                aprobaciones: Vec::new(),
                eventos_handshake: h.eventos.eventos,
                error_pendiente: None,
            }),
            Err(e) => {
                let _ = proceso.cancelar().await;
                Err(e)
            }
        }
    }

    fn nuevo_id(&mut self) -> IdRpc {
        let id = self.siguiente_id;
        self.siguiente_id = self.siguiente_id.saturating_add(1);
        IdRpc::Numero(id)
    }

    /// Envía `session/prompt` registrando la petición como pendiente.
    async fn enviar_prompt(&mut self, contenido: &str) -> Result<(), ErrorAcp> {
        let id = self.nuevo_id();
        let mensaje = codificar_prompt(&id, &self.session_id, contenido)?;
        registrar_peticion(&mut self.peticiones, id.clone(), TipoPeticion::Prompt)?;
        if let Err(e) = self.proceso.escribir_json(&mensaje).await {
            self.peticiones.remove(&id);
            return Err(e.into());
        }
        Ok(())
    }

    /// Envía un mensaje de usuario según el modo indicado (`session/prompt`).
    pub async fn enviar_mensaje(
        &mut self,
        contenido: impl Into<String>,
        modo: ModoEnvio,
    ) -> Result<EstadoEnvio, ErrorAcp> {
        let contenido = contenido.into();
        self.exigir_activa()?;
        self.reportar_error_pendiente()?;
        if modo == ModoEnvio::Dirigir {
            return Err(ErrorAcp::CapacidadNoSoportada("steering"));
        }
        if contenido.trim().is_empty() {
            return Err(ErrorAcp::EntradaInvalida(
                "el contenido del prompt está vacío".to_owned(),
            ));
        }
        if contenido.len() > MAX_BYTES_PROMPT {
            return Err(ErrorAcp::EntradaInvalida(format!(
                "el prompt excede el máximo de {MAX_BYTES_PROMPT} bytes"
            )));
        }
        if self.turno_activo {
            if self.cola_seguimiento.len() >= MAX_COLA_SEGUIMIENTO {
                return Err(ErrorAcp::ColaLlena {
                    maximo: MAX_COLA_SEGUIMIENTO,
                });
            }
            self.cola_seguimiento.push_back(contenido);
            return Ok(EstadoEnvio::Encolado {
                posicion: self.cola_seguimiento.len(),
            });
        }
        if !self.cola_seguimiento.is_empty() {
            // Hay un seguimiento retenido por un fallo de escritura: debe salir
            // antes que el mensaje nuevo, que queda detrás en la cola.
            if self.cola_seguimiento.len() >= MAX_COLA_SEGUIMIENTO {
                return Err(ErrorAcp::ColaLlena {
                    maximo: MAX_COLA_SEGUIMIENTO,
                });
            }
            let siguiente = self.cola_seguimiento.front().cloned();
            if let Some(siguiente) = siguiente {
                // Cualquier error se propaga sin tocar la cola ni encolar el mensaje nuevo.
                self.enviar_prompt(&siguiente).await?;
            }
            self.cola_seguimiento.pop_front();
            self.error_pendiente = None;
            self.turno_activo = true;
            self.turno_interrumpido = false;
            self.reiniciar_estado_transporte();
            self.cola_seguimiento.push_back(contenido);
            return Ok(EstadoEnvio::Encolado {
                posicion: self.cola_seguimiento.len(),
            });
        }
        self.enviar_prompt(&contenido).await?;
        self.turno_activo = true;
        self.turno_interrumpido = false;
        self.reiniciar_estado_transporte();
        Ok(EstadoEnvio::Enviado)
    }

    /// Lee y procesa el siguiente evento de la sesión (`None` al llegar EOF).
    ///
    /// Una línea descartada por exceder el tope de tamaño se informa como
    /// `ErrorAcp::Protocolo`, pero la sesión sigue viva.
    pub async fn siguiente_evento(&mut self) -> Result<Option<EventoAcp>, ErrorAcp> {
        self.reportar_error_pendiente()?;
        if let Some(evento) = self.eventos_handshake.pop_front() {
            return Ok(Some(evento));
        }
        loop {
            let mensaje = match self.proceso.siguiente_linea().await {
                None => {
                    self.marcar_terminada();
                    return Ok(None);
                }
                Some(Linea::Cruda(s)) => return Ok(Some(EventoAcp::LineaCruda(s))),
                Some(Linea::Json(v)) => {
                    // El id se extrae antes para no copiar el mensaje completo.
                    let id_respuesta = id_de_respuesta(&v);
                    match decodificar_valor(v) {
                        Ok(m) => m,
                        Err(e) => {
                            if let Some(id) = id_respuesta {
                                self.descartar_respuesta_ilegible(&id);
                            }
                            return Err(e);
                        }
                    }
                }
                Some(Linea::Truncada { bytes }) => {
                    return Err(ErrorAcp::Protocolo(format!(
                        "línea de stdout descartada por exceder el tope ({bytes} bytes)"
                    )));
                }
            };
            if let Some(evento) = self.procesar(mensaje).await? {
                return Ok(Some(evento));
            }
        }
    }

    /// Si un mensaje ilegible es la respuesta a un prompt pendiente, cierra ese
    /// turno y descarta sus seguimientos; con un id desconocido no hace nada.
    fn descartar_respuesta_ilegible(&mut self, id: &IdRpc) {
        if self.peticiones.get(id) == Some(&TipoPeticion::Prompt) {
            self.peticiones.remove(id);
            self.abandonar_turno_fallido();
        }
    }

    async fn procesar(&mut self, mensaje: MensajeRpc) -> Result<Option<EventoAcp>, ErrorAcp> {
        match mensaje {
            MensajeRpc::RespuestaOk { id, resultado } => {
                match self.peticiones.remove(&id) {
                    Some(TipoPeticion::Prompt) => {}
                    Some(TipoPeticion::Inicializar | TipoPeticion::NuevaSesion) | None => {
                        return Err(ErrorAcp::Protocolo(
                            "respuesta con id desconocido o repetido".to_owned(),
                        ));
                    }
                }
                match decodificar_respuesta_prompt(&resultado) {
                    Ok(res) => {
                        if self.agente == AgenteAcp::Antigravity
                            && res.stop_reason == RazonParada::EndTurn
                            && let Some(tipo) = self.error_transporte.take()
                        {
                            return self.manejar_fin_con_error_transporte(tipo).await;
                        }
                        self.terminar_turno(&res).await?;
                        Ok(Some(EventoAcp::Resultado(res)))
                    }
                    Err(e) => {
                        self.abandonar_turno_fallido();
                        Err(e)
                    }
                }
            }
            MensajeRpc::RespuestaError { id, error } => {
                match self.peticiones.remove(&id) {
                    Some(TipoPeticion::Prompt) => {}
                    Some(TipoPeticion::Inicializar | TipoPeticion::NuevaSesion) | None => {
                        return Err(ErrorAcp::Protocolo(
                            "respuesta con id desconocido o repetido".to_owned(),
                        ));
                    }
                }
                if self.agente == AgenteAcp::Antigravity
                    && self.continuacion_intentada
                    && let Some(tipo) = self.error_transporte_original
                {
                    let error_limpio = error_rpc_transporte(tipo, self.actividad_modelo, true);
                    self.abandonar_turno_fallido();
                    return Ok(Some(EventoAcp::ErrorTurno(error_limpio)));
                }
                self.abandonar_turno_fallido();
                Ok(Some(EventoAcp::ErrorTurno(error)))
            }
            MensajeRpc::SolicitudPermiso(sol) => self.registrar_permiso(sol).await.map(Some),
            MensajeRpc::PeticionNoSoportada { id, metodo, params } => {
                rechazar_peticion(&mut self.proceso, &id).await?;
                Ok(Some(EventoAcp::PeticionNoSoportada { id, metodo, params }))
            }
            MensajeRpc::ActualizacionSesion(a) => {
                if self.agente == AgenteAcp::Antigravity && self.turno_activo {
                    match &a.detalle {
                        DetalleActualizacion::FragmentoMensaje {
                            contenido: BloqueContenido::Texto { texto },
                            ..
                        } => {
                            if let Some(tipo) = clasificar_error_transporte(texto) {
                                // Se retiene sin emitir: si el agente se recupera solo se descarta.
                                self.error_transporte = Some(tipo);
                                return Ok(None);
                            }
                            self.actividad_modelo = true;
                            self.error_transporte = None;
                        }
                        DetalleActualizacion::FragmentoMensaje { .. }
                        | DetalleActualizacion::FragmentoPensamiento { .. }
                        | DetalleActualizacion::LlamadaHerramienta(_)
                        | DetalleActualizacion::ActualizacionHerramienta(_) => {
                            self.actividad_modelo = true;
                            self.error_transporte = None;
                        }
                        DetalleActualizacion::Uso(_)
                        | DetalleActualizacion::ComandosDisponibles(_)
                        | DetalleActualizacion::InfoSesion(_) => {}
                    }
                }
                Ok(Some(EventoAcp::Actualizacion(a)))
            }
            MensajeRpc::Desconocido(v) => Ok(Some(EventoAcp::Desconocido(v))),
        }
    }

    /// Decide si un `end_turn` tras un error de transporte debe intentar una
    /// única continuación o cerrar el turno con un `ErrorTurno` limpio.
    async fn manejar_fin_con_error_transporte(
        &mut self,
        tipo: TipoErrorTransporte,
    ) -> Result<Option<EventoAcp>, ErrorAcp> {
        if self.actividad_modelo && !self.continuacion_intentada && !self.turno_interrumpido {
            self.aprobaciones.clear();
            self.continuacion_intentada = true;
            self.error_transporte_original = Some(tipo);
            if self.enviar_prompt(PROMPT_CONTINUACION).await.is_ok() {
                return Ok(None);
            }
            let error = error_rpc_transporte(tipo, true, true);
            self.abandonar_turno_fallido();
            return Ok(Some(EventoAcp::ErrorTurno(error)));
        }
        let error = error_rpc_transporte(tipo, self.actividad_modelo, self.continuacion_intentada);
        self.abandonar_turno_fallido();
        Ok(Some(EventoAcp::ErrorTurno(error)))
    }

    async fn registrar_permiso(&mut self, sol: SolicitudPermiso) -> Result<EventoAcp, ErrorAcp> {
        if self.aprobaciones.iter().any(|a| a.id == sol.id) {
            return Err(ErrorAcp::Protocolo(
                "id de solicitud de permiso duplicado".to_owned(),
            ));
        }
        // Una solicitud fuera de turno, de otra sesión, con carga enorme o con
        // el turno ya interrumpido no se retiene: se cancela de inmediato y se
        // informa como rechazada, sin quedar pendiente.
        let motivo = if sol.session_id != self.session_id {
            Some("solicitud de permiso de otra sesión".to_owned())
        } else if !self.turno_activo || self.turno_interrumpido {
            Some("solicitud de permiso fuera de turno".to_owned())
        } else if sol.bytes_llamada > MAX_BYTES_ENTRADA_APROBACION {
            Some(format!(
                "llamada demasiado grande ({} bytes; máximo {MAX_BYTES_ENTRADA_APROBACION})",
                sol.bytes_llamada
            ))
        } else {
            None
        };
        if let Some(motivo) = motivo {
            let respuesta = codificar_respuesta_permiso(&sol.id, &DecisionPermiso::Cancelar)?;
            self.proceso.escribir_json(&respuesta).await?;
            return Ok(EventoAcp::SolicitudPermisoRechazada {
                solicitud: sol,
                motivo,
            });
        }
        if self.aprobaciones.len() >= MAX_APROBACIONES_PENDIENTES {
            // El agente no debe quedar esperando una respuesta que no llegará. La escritura es
            // best effort: si falla, el error que importa sigue siendo el exceso de solicitudes.
            let respuesta = codificar_respuesta_permiso(&sol.id, &DecisionPermiso::Cancelar)?;
            let _ = self.proceso.escribir_json(&respuesta).await;
            return Err(ErrorAcp::DemasiadasAprobaciones {
                maximo: MAX_APROBACIONES_PENDIENTES,
            });
        }
        self.aprobaciones.push(AprobacionPendiente {
            id: sol.id.clone(),
            opciones: sol.opciones.iter().map(|o| o.option_id.clone()).collect(),
        });
        Ok(EventoAcp::SolicitudPermiso(sol))
    }

    /// Cierra el turno con el resultado recibido y despacha el siguiente seguimiento si procede.
    async fn terminar_turno(&mut self, res: &ResultadoTurno) -> Result<(), ErrorAcp> {
        let interrumpido = self.turno_interrumpido;
        self.abandonar_turno();
        if interrumpido || res.stop_reason != RazonParada::EndTurn {
            // Los seguimientos de un turno cortado o no terminado con normalidad quedan obsoletos.
            self.cola_seguimiento.clear();
            return Ok(());
        }
        self.despachar_seguimiento().await
    }

    /// Despacha el primer seguimiento de la cola, si existe.
    ///
    /// El mensaje solo sale de la cola si la escritura tuvo éxito; si falla por
    /// E/S, se conserva y el error se reporta más adelante para no perder el
    /// resultado que ya llegó.
    async fn despachar_seguimiento(&mut self) -> Result<(), ErrorAcp> {
        if let Some(siguiente) = self.cola_seguimiento.front().cloned() {
            match self.enviar_prompt(&siguiente).await {
                Ok(()) => {
                    self.cola_seguimiento.pop_front();
                    // Un error de E/S anterior ya no aplica al turno nuevo.
                    self.error_pendiente = None;
                    self.turno_activo = true;
                    self.turno_interrumpido = false;
                    self.reiniciar_estado_transporte();
                }
                Err(ErrorAcp::Io(e)) => self.error_pendiente = Some(e),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Marca el turno como terminado y descarta aprobaciones remanentes.
    fn abandonar_turno(&mut self) {
        self.aprobaciones.clear();
        self.turno_activo = false;
        self.turno_interrumpido = false;
        self.reiniciar_estado_transporte();
    }

    fn reiniciar_estado_transporte(&mut self) {
        self.actividad_modelo = false;
        self.error_transporte = None;
        self.error_transporte_original = None;
        self.continuacion_intentada = false;
    }

    /// Cierra un turno fallido: los seguimientos encolados quedan obsoletos.
    fn abandonar_turno_fallido(&mut self) {
        self.abandonar_turno();
        self.cola_seguimiento.clear();
    }

    /// Responde a una solicitud de aprobación (`session/request_permission`) pendiente.
    pub async fn responder_aprobacion(
        &mut self,
        id: &IdRpc,
        decision: DecisionPermiso,
    ) -> Result<(), ErrorAcp> {
        self.exigir_activa()?;
        let Some(posicion) = self.aprobaciones.iter().position(|a| a.id == *id) else {
            return Err(ErrorAcp::AprobacionDesconocida(id.to_string()));
        };
        if let DecisionPermiso::Seleccionar { option_id } = &decision
            && !self.aprobaciones[posicion].opciones.contains(option_id)
        {
            return Err(ErrorAcp::OpcionPermisoInvalida(option_id.clone()));
        }
        let respuesta = codificar_respuesta_permiso(id, &decision)?;
        // Se retira antes de escribir para impedir respuestas dobles aunque falle la E/S.
        self.aprobaciones.remove(posicion);
        self.proceso.escribir_json(&respuesta).await?;
        Ok(())
    }

    /// Interrumpe el turno activo mediante la notificación `session/cancel` y
    /// cancela cualquier solicitud de permiso que siga pendiente.
    pub async fn interrumpir_turno(&mut self) -> Result<(), ErrorAcp> {
        self.exigir_activa()?;
        if !self.turno_activo {
            return Err(ErrorAcp::SinTurnoActivo);
        }
        let cancelacion = codificar_cancelacion(&self.session_id)?;
        self.cola_seguimiento.clear();
        self.turno_interrumpido = true;
        let pendientes = std::mem::take(&mut self.aprobaciones);
        self.proceso.escribir_json(&cancelacion).await?;
        for aprobacion in pendientes {
            let respuesta =
                codificar_respuesta_permiso(&aprobacion.id, &DecisionPermiso::Cancelar)?;
            self.proceso.escribir_json(&respuesta).await?;
        }
        Ok(())
    }

    /// Cancela toda la sesión matando el árbol de procesos.
    pub async fn cancelar(&mut self) -> Result<Terminacion, ErrorAcp> {
        self.marcar_terminada();
        Ok(self.proceso.cancelar().await?)
    }

    /// Cierra stdin y espera la terminación ordenada del subproceso.
    pub async fn cerrar(&mut self) -> Result<Terminacion, ErrorAcp> {
        self.marcar_terminada();
        self.proceso.cerrar_stdin().await?;
        Ok(self.proceso.esperar().await?)
    }

    /// Identificador de sesión devuelto por `session/new`.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Metadatos negociados en `initialize`.
    pub fn inicializacion(&self) -> &InfoInicializacion {
        &self.inicializacion
    }

    /// Metadatos devueltos en `session/new` (`modes`, `models`, `configOptions`).
    pub fn info_sesion(&self) -> &InfoSesionNueva {
        &self.info_sesion
    }

    /// Indica si hay un turno (`session/prompt`) actualmente en curso.
    pub fn turno_activo(&self) -> bool {
        self.turno_activo
    }

    /// Cantidad de mensajes de seguimiento esperando el fin de turno.
    pub fn pendientes_seguimiento(&self) -> usize {
        self.cola_seguimiento.len()
    }

    /// Cantidad de solicitudes de aprobación aún sin responder.
    pub fn aprobaciones_pendientes(&self) -> usize {
        self.aprobaciones.len()
    }

    /// Últimos bytes registrados en stderr del subproceso, saneados: sin secuencias de
    /// terminal ni caracteres de control o invisibles, salvo `\n` y `\t`.
    ///
    /// Seguridad: sigue siendo contenido no confiable del agente; la capa que lo muestre
    /// debe escapar el marcado propio de su formato.
    pub fn stderr_reciente(&self) -> String {
        texto_visible_multilinea(&self.proceso.stderr_reciente())
    }

    /// Terminación del subproceso si ya terminó; `None` si sigue en marcha.
    pub fn terminacion_actual(&self) -> Option<Terminacion> {
        *self.proceso.terminacion().borrow()
    }

    /// PID del proceso hijo, si está disponible.
    pub fn pid(&self) -> Option<u32> {
        self.proceso.pid()
    }

    /// Memoria actual del subproceso; `None` si ya terminó o la plataforma no
    /// permite medirla.
    pub fn memoria(&self) -> Option<aether_procesos::MemoriaProceso> {
        self.proceso.memoria()
    }

    /// Entrega (una sola vez) el error de escritura diferido, si existe.
    fn reportar_error_pendiente(&mut self) -> Result<(), ErrorAcp> {
        match self.error_pendiente.take() {
            Some(e) => Err(ErrorAcp::Io(e)),
            None => Ok(()),
        }
    }

    fn exigir_activa(&self) -> Result<(), ErrorAcp> {
        if self.terminada {
            Err(ErrorAcp::SesionTerminada)
        } else {
            Ok(())
        }
    }

    fn marcar_terminada(&mut self) {
        self.terminada = true;
        self.turno_activo = false;
        self.turno_interrumpido = false;
        self.reiniciar_estado_transporte();
        self.cola_seguimiento.clear();
        self.aprobaciones.clear();
        self.peticiones.clear();
        self.eventos_handshake.clear();
        self.error_pendiente = None;
    }
}

/// Construye el `ErrorRpc` limpio con el que la sesión reporta un corte de transporte.
fn error_rpc_transporte(
    tipo: TipoErrorTransporte,
    llego_al_modelo: bool,
    continuacion_intentada: bool,
) -> ErrorRpc {
    ErrorRpc {
        codigo: CODIGO_ERROR_TRANSPORTE,
        mensaje: tipo.mensaje().to_owned(),
        datos: Some(json!({
            "categoria": "transporte",
            "tipo": tipo.clave(),
            "reintentable": true,
            "llegoAlModelo": llego_al_modelo,
            "continuacionIntentada": continuacion_intentada,
        })),
    }
}

/// Id de un mensaje sin `method` (una respuesta), si es válido.
fn id_de_respuesta(valor: &Value) -> Option<IdRpc> {
    let obj = valor.as_object()?;
    if obj.contains_key("method") {
        return None;
    }
    obj.get("id").and_then(|v| id_desde_valor(v).ok())
}

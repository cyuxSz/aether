//! Eventos normalizados, decisiones de aprobación y funciones puras de traducción.

use std::fmt;

use serde_json::Value;

use crate::acp::{
    ActualizacionHerramienta, BloqueContenido, DecisionPermiso, DetalleActualizacion, EventoAcp,
    IdRpc, InfoSesionNueva, LlamadaHerramienta, OpcionPermiso, RazonParada, TipoOpcionPermiso,
};
use crate::claude::{
    BloqueAsistente, BloqueUsuario, ContenidoHerramienta, DecisionAprobacion, DeltaBloque,
    DeltaStream, EventoClaude, EventoStream, LimiteTasa, MensajeAsistente, MensajeUsuario,
    ResultadoTurno as ResultadoClaude, SolicitudAprobacion as SolicitudClaude,
};

use super::ErrorAgente;
use super::cuota::{LecturaCuota, detectar_cuota_agotada};

/// Tamaño máximo en bytes de la salida resumida de una herramienta.
pub const MAX_BYTES_SALIDA_RESUMIDA: usize = 512;

/// Mensaje por defecto enviado a Claude Code al denegar sin motivo explícito.
pub const MENSAJE_DENEGACION_POR_DEFECTO: &str = "El usuario rechazó la acción.";

/// Identificador opaco de una solicitud de aprobación pendiente.
///
/// Envuelve el `request_id` de Claude Code o el `IdRpc` de ACP sin exponer
/// detalles internos del protocolo al llamador.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdAprobacion(pub(super) IdAprobacionInterno);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum IdAprobacionInterno {
    Claude(String),
    Acp(IdRpc),
}

impl fmt::Display for IdAprobacion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            IdAprobacionInterno::Claude(id) => f.write_str(id),
            IdAprobacionInterno::Acp(id) => write!(f, "{id}"),
        }
    }
}

/// Acciones disponibles para responder a una `EventoAgente::SolicitudAprobacion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpcionesAprobacion {
    /// Permite ejecutar la acción una sola vez (`DecisionAgente::Permitir`).
    pub permitir_una_vez: bool,
    /// Permite la acción de forma persistente (`DecisionAgente::PermitirSiempre`).
    pub permitir_siempre: bool,
    /// Permite denegar o cancelar la acción (`DecisionAgente::Denegar`).
    pub denegar: bool,
}

/// Decisión normalizada del host frente a una solicitud de aprobación.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionAgente {
    /// Permite ejecutar la acción una sola vez.
    Permitir,
    /// Permite la acción de forma persistente cuando el proveedor lo ofrece.
    PermitirSiempre,
    /// Deniega la acción con un motivo opcional visible para el agente.
    Denegar { mensaje: Option<String> },
}

/// Estado normalizado de una ejecución de herramienta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EstadoHerramienta {
    Pendiente,
    EnProgreso,
    Completada,
    Fallida,
    Otro(String),
}

/// Razón normalizada por la que finalizó un turno.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RazonFinTurno {
    Completado,
    Cancelado,
    Error,
    Rechazo,
    LimiteTokens,
    Otro(String),
}

/// Evento normalizado emitido por cualquier proveedor soportado.
///
/// Seguridad: los textos contenidos en los eventos provienen del subproceso
/// y son datos no confiables; deben escaparse antes de mostrarse al usuario.
#[derive(Clone, Debug, PartialEq)]
pub enum EventoAgente {
    /// Sesión inicializada con identificador y modelo opcional.
    SesionLista {
        session_id: String,
        modelo: Option<String>,
    },
    /// Fragmento incremental (delta) de texto del asistente.
    TextoParcial { texto: String },
    /// Mensaje de texto completo del asistente cuando no hubo parciales previos.
    MensajeCompleto { texto: String },
    /// Fragmento o bloque de razonamiento interno expuesto por el agente.
    Pensamiento { texto: String },
    /// Inicio de una llamada a herramienta.
    HerramientaIniciada {
        id: String,
        nombre: String,
        titulo: Option<String>,
        tipo: Option<String>,
    },
    /// Actualización de estado o resultado resumido de una herramienta.
    HerramientaActualizada {
        id: String,
        estado: EstadoHerramienta,
        salida: Option<String>,
    },
    /// Solicitud interactiva de aprobación del host.
    SolicitudAprobacion {
        id: IdAprobacion,
        herramienta: String,
        descripcion: String,
        opciones: OpcionesAprobacion,
    },
    /// Solicitud de aprobación que la sesión ya rechazó automáticamente.
    ///
    /// Es solo informativa: no queda pendiente ni admite respuesta.
    AprobacionRechazada {
        herramienta: String,
        descripcion: String,
        motivo: String,
    },
    /// Contadores de consumo de tokens y costo opcional.
    Uso {
        tokens_entrada: Option<u64>,
        tokens_salida: Option<u64>,
        tokens_total: Option<u64>,
        costo_usd: Option<f64>,
    },
    /// Información de límites de tasa reportada por Claude Code.
    LimiteTasa(LimiteTasa),
    /// Lectura de cuota normalizada desde mensajes de protocolo o errores de turno.
    Cuota(LecturaCuota),
    /// Finalización del turno en curso.
    FinTurno {
        razon: RazonFinTurno,
        mensaje_error: Option<String>,
    },
    /// Aviso no fatal (línea cruda, error de control, permiso denegado o petición rechazada).
    Aviso { texto: String },
    /// Mensaje o bloque JSON no modelado; conserva el valor crudo.
    Otro(Value),
}

/// Máximo de identificadores de mensajes con parciales recordados por turno.
const MAX_IDS_PARCIALES: usize = 32;

/// Traductor con estado mínimo para eventos de Claude Code.
///
/// Evita duplicar texto cuando Claude emite deltas parciales (`stream_event`)
/// seguidos del mensaje completo (`assistant`) y detecta cancelaciones del turno.
#[derive(Clone, Debug, Default)]
pub struct TraductorClaude {
    /// Identificador del mensaje de streaming en curso, si se conoce.
    id_mensaje_stream: Option<String>,
    /// Identificadores de mensajes para los que ya se emitieron parciales.
    ids_con_parciales: Vec<String>,
    /// Se emitieron parciales sin identificador de mensaje.
    parcial_sin_id: bool,
    /// El turno mostró señales de interrupción por parte del usuario.
    hubo_aborto_en_turno: bool,
}

impl TraductorClaude {
    /// Crea un traductor limpio sin estado acumulado.
    pub fn new() -> Self {
        Self::default()
    }

    /// Traduce un `EventoClaude` en cero, uno o varios `EventoAgente`.
    pub fn traducir(&mut self, evento: EventoClaude) -> Vec<EventoAgente> {
        match evento {
            EventoClaude::SistemaInit(init) => vec![EventoAgente::SesionLista {
                session_id: init.session_id,
                modelo: init.modelo,
            }],
            EventoClaude::SistemaEstado(_)
            | EventoClaude::HookIniciado(_)
            | EventoClaude::HookRespondido(_)
            | EventoClaude::TokensPensamiento(_) => Vec::new(),
            EventoClaude::PermisoDenegado(p) => vec![EventoAgente::Aviso {
                texto: format!("Permiso denegado para {}: {}", p.tool_name, p.message),
            }],
            EventoClaude::Asistente(msg) => self.traducir_asistente(msg),
            EventoClaude::Usuario(msg) => self.traducir_usuario(msg),
            EventoClaude::EventoStream(ev) => self.traducir_stream(ev),
            EventoClaude::LimiteTasa(l) => {
                let lectura = LecturaCuota::desde_limite_tasa(&l);
                let mut eventos = vec![EventoAgente::LimiteTasa(l)];
                if lectura.tiene_datos() {
                    eventos.push(EventoAgente::Cuota(lectura));
                }
                eventos
            }
            EventoClaude::SolicitudAprobacion(sol) => vec![traducir_aprobacion_claude(sol)],
            EventoClaude::SolicitudAprobacionRechazada { solicitud, motivo } => {
                let descripcion = descripcion_aprobacion_claude(&solicitud);
                vec![EventoAgente::AprobacionRechazada {
                    herramienta: solicitud.tool_name,
                    descripcion,
                    motivo,
                }]
            }
            EventoClaude::RespuestaControl(r) => match r.error {
                Some(error) => vec![EventoAgente::Aviso {
                    texto: format!("Error de control ({}): {error}", r.subtype),
                }],
                None => Vec::new(),
            },
            EventoClaude::Resultado(res) => {
                let eventos = self.traducir_resultado(&res);
                self.reiniciar();
                eventos
            }
            EventoClaude::Desconocido(v) => vec![EventoAgente::Otro(v)],
            EventoClaude::LineaCruda(l) => vec![EventoAgente::Aviso { texto: l }],
        }
    }

    /// Limpia el estado acumulado del turno en curso.
    pub fn reiniciar(&mut self) {
        self.id_mensaje_stream = None;
        self.ids_con_parciales.clear();
        self.parcial_sin_id = false;
        self.hubo_aborto_en_turno = false;
    }

    fn traducir_stream(&mut self, ev: EventoStream) -> Vec<EventoAgente> {
        match ev.evento {
            DeltaStream::MessageStart { id, .. } => {
                if id.is_some() {
                    self.id_mensaje_stream = id.or(ev.api_message_id);
                } else {
                    self.id_mensaje_stream = ev.api_message_id;
                }
                Vec::new()
            }
            DeltaStream::ContentBlockDelta {
                delta: DeltaBloque::Texto { texto },
                ..
            } => {
                if texto.is_empty() {
                    return Vec::new();
                }
                let id = ev.api_message_id.or_else(|| self.id_mensaje_stream.clone());
                self.registrar_parcial(id);
                vec![EventoAgente::TextoParcial { texto }]
            }
            DeltaStream::ContentBlockDelta {
                delta: DeltaBloque::Desconocido(v),
                ..
            }
            | DeltaStream::Desconocido(v) => vec![EventoAgente::Otro(v)],
            DeltaStream::ContentBlockStart { .. }
            | DeltaStream::ContentBlockStop { .. }
            | DeltaStream::MessageDelta { .. }
            | DeltaStream::MessageStop => Vec::new(),
        }
    }

    fn registrar_parcial(&mut self, id: Option<String>) {
        match id {
            Some(id) => {
                if !self.ids_con_parciales.contains(&id) {
                    if self.ids_con_parciales.len() >= MAX_IDS_PARCIALES {
                        self.ids_con_parciales.remove(0);
                    }
                    self.ids_con_parciales.push(id);
                }
            }
            None => self.parcial_sin_id = true,
        }
    }

    fn hubo_parciales(&self, id: Option<&str>) -> bool {
        match id {
            Some(id) => {
                self.ids_con_parciales.iter().any(|i| i == id)
                    || (self.parcial_sin_id && self.ids_con_parciales.is_empty())
            }
            None => self.parcial_sin_id || !self.ids_con_parciales.is_empty(),
        }
    }

    fn traducir_asistente(&mut self, msg: MensajeAsistente) -> Vec<EventoAgente> {
        if msg.abortado {
            self.hubo_aborto_en_turno = true;
        }
        let con_parciales = self.hubo_parciales(msg.id.as_deref());
        let mut eventos = Vec::new();
        for bloque in msg.bloques {
            match bloque {
                BloqueAsistente::Texto { texto } => {
                    if !con_parciales && !texto.trim().is_empty() {
                        eventos.push(EventoAgente::MensajeCompleto { texto });
                    }
                }
                BloqueAsistente::Pensamiento { pensamiento, .. } => {
                    if !pensamiento.trim().is_empty() {
                        eventos.push(EventoAgente::Pensamiento { texto: pensamiento });
                    }
                }
                BloqueAsistente::UsoHerramienta {
                    id,
                    nombre,
                    entrada,
                } => {
                    let titulo = titulo_desde_entrada(&entrada);
                    eventos.push(EventoAgente::HerramientaIniciada {
                        id,
                        nombre,
                        titulo,
                        tipo: None,
                    });
                }
                BloqueAsistente::Desconocido(v) => eventos.push(EventoAgente::Otro(v)),
            }
        }
        eventos
    }

    fn traducir_usuario(&mut self, msg: MensajeUsuario) -> Vec<EventoAgente> {
        let mut eventos = Vec::new();
        for bloque in msg.bloques {
            match bloque {
                BloqueUsuario::ResultadoHerramienta {
                    tool_use_id,
                    contenido,
                    es_error,
                } => {
                    let texto = match contenido {
                        ContenidoHerramienta::Texto(t) => t,
                        ContenidoHerramienta::Otro(v) => v.to_string(),
                    };
                    eventos.push(EventoAgente::HerramientaActualizada {
                        id: tool_use_id,
                        estado: if es_error {
                            EstadoHerramienta::Fallida
                        } else {
                            EstadoHerramienta::Completada
                        },
                        salida: resumir_salida(&texto),
                    });
                }
                BloqueUsuario::Texto { texto } => {
                    if texto.trim() == MARCA_INTERRUPCION_CLAUDE {
                        self.hubo_aborto_en_turno = true;
                    }
                }
                BloqueUsuario::Desconocido(v) => eventos.push(EventoAgente::Otro(v)),
            }
        }
        eventos
    }

    fn traducir_resultado(&self, res: &ResultadoClaude) -> Vec<EventoAgente> {
        let mut eventos = Vec::new();
        if res.uso.is_some() || res.costo_total_usd.is_some() {
            eventos.push(EventoAgente::Uso {
                tokens_entrada: res.uso.as_ref().map(|u| u.input_tokens),
                tokens_salida: res.uso.as_ref().map(|u| u.output_tokens),
                tokens_total: None,
                costo_usd: res.costo_total_usd,
            });
        }
        let aborto_terminal = res.terminal_reason.as_deref().is_some_and(|t| {
            let t = t.to_ascii_lowercase();
            t.contains("abort") || t.contains("interrupt")
        });
        let (razon, mensaje_error) = if self.hubo_aborto_en_turno || aborto_terminal {
            (RazonFinTurno::Cancelado, None)
        } else if res.es_error || res.subtype.starts_with("error") {
            (RazonFinTurno::Error, Some(mensaje_error_claude(res)))
        } else {
            match res.stop_reason.as_deref() {
                Some("max_tokens") => (RazonFinTurno::LimiteTokens, None),
                Some("refusal") => (RazonFinTurno::Rechazo, None),
                _ => (RazonFinTurno::Completado, None),
            }
        };
        let es_error = res.es_error || res.subtype.starts_with("error");
        if razon == RazonFinTurno::Error {
            let texto = mensaje_error.as_deref().unwrap_or_default();
            if let Some(lectura) = detectar_cuota_agotada(None, texto, None) {
                eventos.push(EventoAgente::Cuota(lectura));
            }
        } else if !es_error
            && let Some(costo) = res.costo_total_usd.filter(|c| c.is_finite() && *c >= 0.0)
        {
            eventos.push(EventoAgente::Cuota(LecturaCuota {
                costo_usd: Some(costo),
                ..LecturaCuota::default()
            }));
        }
        eventos.push(EventoAgente::FinTurno {
            razon,
            mensaje_error,
        });
        eventos
    }
}

/// Texto que Claude Code inserta como mensaje de usuario al interrumpir un turno.
const MARCA_INTERRUPCION_CLAUDE: &str = "[Request interrupted by user]";

fn mensaje_error_claude(res: &ResultadoClaude) -> String {
    let errores: Vec<&str> = res
        .errores
        .iter()
        .map(String::as_str)
        .filter(|e| !e.trim().is_empty())
        .collect();
    if !errores.is_empty() {
        return errores.join("; ");
    }
    match res.resultado.as_deref() {
        Some(r) if !r.trim().is_empty() => r.to_owned(),
        _ => res.subtype.clone(),
    }
}

fn titulo_desde_entrada(entrada: &Value) -> Option<String> {
    ["file_path", "path", "command", "description"]
        .iter()
        .find_map(|clave| entrada.get(*clave).and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn descripcion_aprobacion_claude(sol: &SolicitudClaude) -> String {
    let detalle = sol
        .descripcion
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| titulo_desde_entrada(&sol.entrada));
    descripcion_legible(&sol.tool_name, detalle.as_deref())
}

fn traducir_aprobacion_claude(sol: SolicitudClaude) -> EventoAgente {
    let descripcion = descripcion_aprobacion_claude(&sol);
    EventoAgente::SolicitudAprobacion {
        id: IdAprobacion(IdAprobacionInterno::Claude(sol.request_id)),
        herramienta: sol.tool_name,
        descripcion,
        opciones: OpcionesAprobacion {
            permitir_una_vez: true,
            permitir_siempre: false,
            denegar: true,
        },
    }
}

fn descripcion_legible(herramienta: &str, detalle: Option<&str>) -> String {
    match detalle.map(str::trim) {
        Some(d) if !d.is_empty() && d != herramienta => format!("{herramienta}: {d}"),
        _ => herramienta.to_owned(),
    }
}

/// Acota un texto a `MAX_BYTES_SALIDA_RESUMIDA` respetando límites UTF-8.
fn resumir_salida(texto: &str) -> Option<String> {
    if texto.trim().is_empty() {
        return None;
    }
    if texto.len() <= MAX_BYTES_SALIDA_RESUMIDA {
        return Some(texto.to_owned());
    }
    const PUNTOS: &str = "...";
    let mut corte = MAX_BYTES_SALIDA_RESUMIDA - PUNTOS.len();
    while !texto.is_char_boundary(corte) {
        corte -= 1;
    }
    Some(format!("{}{PUNTOS}", &texto[..corte]))
}

/// Traduce un único `EventoClaude` sin estado previo.
pub fn traducir_claude(evento: EventoClaude) -> Vec<EventoAgente> {
    TraductorClaude::new().traducir(evento)
}

/// Construye el evento inicial `EventoAgente::SesionLista` a partir de `session/new` en ACP.
pub fn sesion_lista_acp(info: &InfoSesionNueva) -> EventoAgente {
    let modelo = info
        .modelos
        .as_ref()
        .map(|m| m.modelo_actual.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| {
            info.opciones_config
                .iter()
                .find(|o| o.categoria.as_deref() == Some("model") || o.id == "model")
                .and_then(|o| o.valor_actual.clone())
                .filter(|m| !m.trim().is_empty())
        });
    EventoAgente::SesionLista {
        session_id: info.session_id.clone(),
        modelo,
    }
}

fn texto_de_bloque(b: &BloqueContenido) -> Result<&str, Value> {
    match b {
        BloqueContenido::Texto { texto } => Ok(texto),
        BloqueContenido::Desconocido(v) => Err(v.clone()),
    }
}

fn estado_acp(estado: Option<&str>) -> EstadoHerramienta {
    match estado {
        None | Some("in_progress") => EstadoHerramienta::EnProgreso,
        Some("pending") => EstadoHerramienta::Pendiente,
        Some("completed") => EstadoHerramienta::Completada,
        Some("failed") => EstadoHerramienta::Fallida,
        Some(otro) => EstadoHerramienta::Otro(otro.to_owned()),
    }
}

/// Extrae el texto de una lista de contenidos de herramienta ACP.
fn texto_de_contenido(contenido: &[Value]) -> String {
    let textos: Vec<&str> = contenido
        .iter()
        .filter_map(|c| {
            c.pointer("/content/text")
                .or_else(|| c.get("text"))
                .and_then(Value::as_str)
        })
        .filter(|t| !t.is_empty())
        .collect();
    textos.join("\n")
}

fn salida_acp(a: &ActualizacionHerramienta) -> Option<String> {
    let texto = texto_de_contenido(&a.contenido);
    if !texto.is_empty() {
        return resumir_salida(&texto);
    }
    match a.salida_cruda.as_ref()? {
        Value::String(s) => resumir_salida(s),
        Value::Null => None,
        otro => resumir_salida(&otro.to_string()),
    }
}

fn razon_acp(razon: RazonParada) -> RazonFinTurno {
    match razon {
        RazonParada::EndTurn => RazonFinTurno::Completado,
        RazonParada::Cancelled => RazonFinTurno::Cancelado,
        RazonParada::MaxTokens => RazonFinTurno::LimiteTokens,
        RazonParada::Refusal => RazonFinTurno::Rechazo,
        RazonParada::MaxTurnRequests => RazonFinTurno::Otro("max_turn_requests".to_owned()),
        RazonParada::Otro(s) => RazonFinTurno::Otro(s),
    }
}

/// Traduce un `EventoAcp` en cero, uno o varios `EventoAgente`.
pub fn traducir_acp(evento: EventoAcp) -> Vec<EventoAgente> {
    match evento {
        EventoAcp::Actualizacion(act) => match act.detalle {
            DetalleActualizacion::FragmentoMensaje { contenido, .. } => {
                match texto_de_bloque(&contenido) {
                    Ok("") => Vec::new(),
                    Ok(t) => vec![EventoAgente::TextoParcial {
                        texto: t.to_owned(),
                    }],
                    Err(v) => vec![EventoAgente::Otro(v)],
                }
            }
            DetalleActualizacion::FragmentoPensamiento { contenido, .. } => {
                match texto_de_bloque(&contenido) {
                    Ok("") => Vec::new(),
                    Ok(t) => vec![EventoAgente::Pensamiento {
                        texto: t.to_owned(),
                    }],
                    Err(v) => vec![EventoAgente::Otro(v)],
                }
            }
            DetalleActualizacion::LlamadaHerramienta(l) => {
                let nombre = nombre_herramienta_acp(&l);
                vec![EventoAgente::HerramientaIniciada {
                    id: l.tool_call_id,
                    nombre,
                    titulo: l.titulo,
                    tipo: l.tipo,
                }]
            }
            DetalleActualizacion::ActualizacionHerramienta(a) => {
                let salida = salida_acp(&a);
                vec![EventoAgente::HerramientaActualizada {
                    id: a.tool_call_id,
                    estado: estado_acp(a.estado.as_deref()),
                    salida,
                }]
            }
            DetalleActualizacion::Uso(u) => {
                let lectura = LecturaCuota::desde_uso_acp(&u);
                let mut eventos = vec![EventoAgente::Uso {
                    tokens_entrada: None,
                    tokens_salida: None,
                    tokens_total: u.usados,
                    costo_usd: u.costo.filter(|c| c.moneda == "USD").map(|c| c.monto),
                }];
                eventos.extend(lectura.map(EventoAgente::Cuota));
                eventos
            }
            DetalleActualizacion::ComandosDisponibles(_) | DetalleActualizacion::InfoSesion(_) => {
                Vec::new()
            }
        },
        EventoAcp::SolicitudPermiso(sol) => {
            let herramienta = nombre_herramienta_acp(&sol.llamada);
            let descripcion = descripcion_legible(&herramienta, sol.llamada.titulo.as_deref());
            let tiene = |tipo: TipoOpcionPermiso| sol.opciones.iter().any(|o| o.tipo == tipo);
            vec![EventoAgente::SolicitudAprobacion {
                id: IdAprobacion(IdAprobacionInterno::Acp(sol.id.clone())),
                herramienta,
                descripcion,
                opciones: OpcionesAprobacion {
                    permitir_una_vez: tiene(TipoOpcionPermiso::AllowOnce),
                    permitir_siempre: tiene(TipoOpcionPermiso::AllowAlways),
                    denegar: true,
                },
            }]
        }
        EventoAcp::SolicitudPermisoRechazada { solicitud, motivo } => {
            let herramienta = nombre_herramienta_acp(&solicitud.llamada);
            let descripcion =
                descripcion_legible(&herramienta, solicitud.llamada.titulo.as_deref());
            vec![EventoAgente::AprobacionRechazada {
                herramienta,
                descripcion,
                motivo,
            }]
        }
        EventoAcp::PeticionNoSoportada { metodo, .. } => vec![EventoAgente::Aviso {
            texto: format!("Petición no soportada del agente: {metodo}"),
        }],
        EventoAcp::Resultado(res) => {
            let mut eventos = Vec::new();
            if let Some(u) = res.uso {
                eventos.push(EventoAgente::Uso {
                    tokens_entrada: Some(u.input_tokens),
                    tokens_salida: Some(u.output_tokens),
                    tokens_total: Some(u.total_tokens),
                    costo_usd: None,
                });
            }
            eventos.push(EventoAgente::FinTurno {
                razon: razon_acp(res.stop_reason),
                mensaje_error: None,
            });
            eventos
        }
        EventoAcp::ErrorTurno(e) => {
            let mut eventos = Vec::new();
            if let Some(lectura) =
                detectar_cuota_agotada(Some(e.codigo), &e.mensaje, e.datos.as_ref())
            {
                eventos.push(EventoAgente::Cuota(lectura));
            }
            eventos.push(EventoAgente::FinTurno {
                razon: RazonFinTurno::Error,
                mensaje_error: Some(format!("({}) {}", e.codigo, e.mensaje)),
            });
            eventos
        }
        EventoAcp::Desconocido(v) => vec![EventoAgente::Otro(v)],
        EventoAcp::LineaCruda(l) => vec![EventoAgente::Aviso { texto: l }],
    }
}

fn nombre_herramienta_acp(l: &LlamadaHerramienta) -> String {
    [l.nombre.as_deref(), l.titulo.as_deref()]
        .into_iter()
        .flatten()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("herramienta")
        .to_owned()
}

/// Convierte una `DecisionAgente` a `claude::DecisionAprobacion`.
pub fn resolver_decision_claude(
    decision: DecisionAgente,
) -> Result<DecisionAprobacion, ErrorAgente> {
    match decision {
        DecisionAgente::Permitir => Ok(DecisionAprobacion::Permitir {
            entrada_actualizada: None,
        }),
        DecisionAgente::PermitirSiempre => Err(ErrorAgente::OpcionNoDisponible("permitir_siempre")),
        DecisionAgente::Denegar { mensaje } => {
            let mensaje = mensaje
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| MENSAJE_DENEGACION_POR_DEFECTO.to_owned());
            Ok(DecisionAprobacion::Denegar { mensaje })
        }
    }
}

/// Convierte una `DecisionAgente` a `acp::DecisionPermiso` según las opciones ofrecidas.
pub fn resolver_decision_acp(
    decision: &DecisionAgente,
    opciones: &[OpcionPermiso],
) -> Result<DecisionPermiso, ErrorAgente> {
    let buscar = |tipo: TipoOpcionPermiso| {
        opciones
            .iter()
            .find(|o| o.tipo == tipo)
            .map(|o| DecisionPermiso::Seleccionar {
                option_id: o.option_id.clone(),
            })
    };
    match decision {
        DecisionAgente::Permitir => buscar(TipoOpcionPermiso::AllowOnce)
            .ok_or(ErrorAgente::OpcionNoDisponible("permitir_una_vez")),
        DecisionAgente::PermitirSiempre => buscar(TipoOpcionPermiso::AllowAlways)
            .ok_or(ErrorAgente::OpcionNoDisponible("permitir_siempre")),
        DecisionAgente::Denegar { .. } => Ok(buscar(TipoOpcionPermiso::RejectOnce)
            .or_else(|| buscar(TipoOpcionPermiso::RejectAlways))
            .unwrap_or(DecisionPermiso::Cancelar)),
    }
}

//! Ciclo de vida de una sesión del CLI de Claude Code sobre `aether-procesos`.

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::Duration;

use aether_procesos::{Linea, MemoriaProceso, Proceso, Spec, Terminacion};
use serde_json::Value;

use crate::{EstadoEnvio, ModoEnvio};

use super::ErrorClaude;
use super::protocolo::{
    DecisionAprobacion, EventoClaude, SolicitudAprobacion, codificar_inicializacion,
    codificar_interrupcion, codificar_mensaje_usuario, codificar_respuesta_aprobacion,
    decodificar_valor, texto_visible_multilinea,
};

/// Límite de mensajes encolados localmente en espera del fin de turno.
pub const MAX_COLA_SEGUIMIENTO: usize = 16;

/// Límite de solicitudes de aprobación pendientes simultáneas.
pub const MAX_APROBACIONES_PENDIENTES: usize = 64;

/// Tamaño máximo, en bytes serializados, de la entrada de una aprobación.
pub const MAX_BYTES_ENTRADA_APROBACION: usize = 1024 * 1024;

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
    /// Tope opcional del heap de V8 en MiB (`NODE_OPTIONS=--max-old-space-size`).
    /// `None` no modifica `NODE_OPTIONS`; `Some(0)` se rechaza.
    pub max_old_space_mb: Option<u32>,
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
            max_old_space_mb: None,
        }
    }
}

/// Longitud máxima en bytes de `modelo` y `reanudar`.
const MAX_LONGITUD_VALOR: usize = 128;

/// Reglas de permisos pasadas con `--settings`: las herramientas que modifican
/// archivos o ejecutan comandos siempre preguntan al host.
///
/// Las reglas `ask` prevalecen sobre las `allow` de cualquier otro origen
/// (`~/.claude/settings.json`, `.claude/settings.json`,
/// `.claude/settings.local.json` del proyecto o de una carpeta padre) y sobre
/// un hook `PreToolUse` que devuelva `allow`. Sin ellas, una regla `allow`
/// heredada hace que el CLI ejecute la herramienta sin emitir `can_use_tool`.
const AJUSTES_PERMISOS: &str =
    r#"{"permissions":{"ask":["Write","Edit","NotebookEdit","Bash","PowerShell"]}}"#;

/// Flags fijos del CLI: E/S NDJSON y aprobaciones delegadas al host por stdio.
///
/// `manual` es el nombre documentado del modo que pregunta antes de editar o
/// ejecutar (el CLI acepta `default` como alias, pero ya no figura en `--help`).
const ARGUMENTOS_BASE: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--permission-mode",
    "manual",
    "--permission-prompts",
    "host",
    "--permission-prompt-tool",
    "stdio",
    "--settings",
    AJUSTES_PERMISOS,
];

fn validar_valor(
    campo: &str,
    valor: &str,
    permitido: impl Fn(char) -> bool,
) -> Result<(), ErrorClaude> {
    let invalido = |motivo: &str| {
        Err(ErrorClaude::ConfiguracionInvalida(format!(
            "{campo} inválido: {motivo}"
        )))
    };
    if valor.is_empty() {
        return invalido("vacío");
    }
    if valor.starts_with('-') {
        return invalido("no puede empezar por '-'");
    }
    if valor.len() > MAX_LONGITUD_VALOR {
        return invalido("demasiado largo");
    }
    if !valor.chars().all(permitido) {
        return invalido("contiene caracteres no permitidos");
    }
    Ok(())
}

fn validar_env(clave: &OsStr, valor: &OsStr) -> Result<(), ErrorClaude> {
    let clave_txt = clave.to_string_lossy();
    if clave_txt.is_empty() || clave_txt.contains(['=', '\0']) {
        return Err(ErrorClaude::ConfiguracionInvalida(format!(
            "nombre de variable de entorno inválido: {clave_txt:?}"
        )));
    }
    if valor.to_string_lossy().contains('\0') {
        return Err(ErrorClaude::ConfiguracionInvalida(format!(
            "valor de variable de entorno inválido para {clave_txt:?}"
        )));
    }
    Ok(())
}

impl ConfigClaude {
    /// Valida y construye la lista de argumentos del CLI.
    pub fn argumentos(&self) -> Result<Vec<String>, ErrorClaude> {
        let mut args: Vec<String> = ARGUMENTOS_BASE.iter().map(|s| (*s).to_owned()).collect();
        if let Some(modelo) = &self.modelo {
            validar_valor("modelo", modelo, |c| {
                c.is_ascii_alphanumeric() || "._-:/[]".contains(c)
            })?;
            args.push("--model".to_owned());
            args.push(modelo.clone());
        }
        if let Some(id) = &self.reanudar {
            validar_valor("reanudar", id, |c| {
                c.is_ascii_alphanumeric() || c == '-' || c == '_'
            })?;
            args.push("--resume".to_owned());
            args.push(id.clone());
        }
        if self.incluir_mensajes_parciales {
            args.push("--include-partial-messages".to_owned());
        }
        Ok(args)
    }
}

/// Valida `config` y construye el `Spec` listo para `aether_procesos::lanzar`.
///
/// El hijo recibe solo la lista blanca de entorno del runner más las
/// variables explícitas de `config.env`.
pub fn construir_spec(config: &ConfigClaude) -> Result<Spec, ErrorClaude> {
    if config.programa.is_empty() {
        return Err(ErrorClaude::ConfiguracionInvalida(
            "programa vacío".to_string(),
        ));
    }
    for (clave, valor) in &config.env {
        validar_env(clave, valor)?;
    }
    if config.max_old_space_mb == Some(0) {
        return Err(ErrorClaude::ConfiguracionInvalida(
            "max_old_space_mb debe ser mayor que 0".to_string(),
        ));
    }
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

fn nuevo_request_id(prefijo: &str) -> String {
    format!("{prefijo}-{}", uuid::Uuid::now_v7())
}

/// Sesión activa del CLI de Claude Code sobre pipes stdio.
pub struct SesionClaude {
    proceso: Proceso,
    session_id: Option<String>,
    turno_activo: bool,
    turno_interrumpido: bool,
    terminada: bool,
    cola_seguimiento: VecDeque<String>,
    aprobaciones: HashMap<String, Value>,
    /// Error de escritura ocurrido al despachar un seguimiento tras un
    /// `result`. El `result` se entrega igualmente; el error se reporta una
    /// sola vez en la siguiente llamada a `enviar_mensaje` o `siguiente_evento`.
    error_pendiente: Option<std::io::Error>,
}

impl SesionClaude {
    /// Lanza el proceso y envía el handshake `initialize` por stdin.
    ///
    /// No espera respuesta: el CLI puede no emitir nada hasta recibir el
    /// primer mensaje de usuario.
    pub async fn iniciar(config: ConfigClaude) -> Result<Self, ErrorClaude> {
        let spec = construir_spec(&config)?;
        let mut proceso = aether_procesos::lanzar(spec)?;
        let init = codificar_inicializacion(&nuevo_request_id("init"))?;
        proceso.escribir_json(&init).await?;
        Ok(Self {
            proceso,
            session_id: None,
            turno_activo: false,
            turno_interrumpido: false,
            terminada: false,
            cola_seguimiento: VecDeque::new(),
            aprobaciones: HashMap::new(),
            error_pendiente: None,
        })
    }

    /// Envía un mensaje de usuario según el modo indicado.
    pub async fn enviar_mensaje(
        &mut self,
        contenido: impl Into<String>,
        modo: ModoEnvio,
    ) -> Result<EstadoEnvio, ErrorClaude> {
        let contenido = contenido.into();
        self.exigir_activa()?;
        self.reportar_error_pendiente()?;
        if modo == ModoEnvio::Dirigir {
            return Err(ErrorClaude::CapacidadNoSoportada("steering"));
        }
        let mensaje = codificar_mensaje_usuario(&contenido)?;
        if self.turno_activo {
            if self.cola_seguimiento.len() >= MAX_COLA_SEGUIMIENTO {
                return Err(ErrorClaude::ColaLlena {
                    maximo: MAX_COLA_SEGUIMIENTO,
                });
            }
            self.cola_seguimiento.push_back(contenido);
            return Ok(EstadoEnvio::Encolado {
                posicion: self.cola_seguimiento.len(),
            });
        }
        self.proceso.escribir_json(&mensaje).await?;
        self.turno_activo = true;
        self.turno_interrumpido = false;
        Ok(EstadoEnvio::Enviado)
    }

    /// Espera hasta que `siguiente_evento` tenga algo que leer sin esperar
    /// salida nueva del agente. No consume nada y se puede cancelar sin perder
    /// eventos.
    pub async fn esperar_evento(&mut self) {
        if self.error_pendiente.is_some() {
            return;
        }
        self.proceso.esperar_linea().await;
    }

    /// Lee y decodifica el siguiente evento del subproceso (`None` al llegar EOF).
    ///
    /// Una línea descartada por exceder el tope de tamaño se informa como
    /// `ErrorClaude::Protocolo` y las siguientes se pueden seguir leyendo. Si
    /// había un turno activo, la línea perdida pudo ser su `result`, así que no
    /// se puede saber si el turno sigue: la sesión deja de aceptar escrituras
    /// (`SesionTerminada`) y el llamador debe cerrarla o cancelarla.
    pub async fn siguiente_evento(&mut self) -> Result<Option<EventoClaude>, ErrorClaude> {
        self.reportar_error_pendiente()?;
        let evento = match self.proceso.siguiente_linea().await {
            None => {
                self.marcar_terminada();
                return Ok(None);
            }
            Some(Linea::Cruda(s)) => return Ok(Some(EventoClaude::LineaCruda(s))),
            Some(Linea::Json(v)) => decodificar_valor(v)?,
            Some(Linea::Truncada { bytes }) => {
                // Sin el contenido no se sabe si era el `result` del turno: con
                // un turno activo la sesión ya no puede seguir escribiéndose.
                if self.turno_activo {
                    self.marcar_terminada();
                }
                return Err(ErrorClaude::Protocolo(format!(
                    "línea de stdout descartada por exceder el tope ({bytes} bytes)"
                )));
            }
        };
        if self.terminada {
            return Ok(Some(evento));
        }
        self.procesar(evento).await.map(Some)
    }

    /// Actualiza el estado de la sesión a partir de un evento recibido y
    /// devuelve el evento a entregar.
    ///
    /// Una solicitud de aprobación que se deniega automáticamente se entrega
    /// como `SolicitudAprobacionRechazada`, nunca como pendiente.
    async fn procesar(&mut self, evento: EventoClaude) -> Result<EventoClaude, ErrorClaude> {
        let evento = match evento {
            EventoClaude::SolicitudAprobacion(sol) => return self.procesar_aprobacion(sol).await,
            otro => otro,
        };
        match &evento {
            EventoClaude::SistemaInit(init) => {
                self.session_id = Some(init.session_id.clone());
            }
            EventoClaude::Resultado(res) => {
                if self.session_id.is_none() {
                    self.session_id = res.session_id.clone().filter(|s| !s.trim().is_empty());
                }
                self.aprobaciones.clear();
                let interrumpido = self.turno_interrumpido;
                self.turno_activo = false;
                self.turno_interrumpido = false;
                if res.es_error && !interrumpido {
                    // Los seguimientos de un turno fallido quedan obsoletos. En un
                    // turno interrumpido la cola solo tiene mensajes posteriores a
                    // la interrupción, que sí deben enviarse.
                    self.cola_seguimiento.clear();
                } else if let Some(siguiente) = self.cola_seguimiento.front() {
                    // El mensaje solo sale de la cola si la escritura tuvo éxito;
                    // si falla, se conserva y el error se reporta más adelante
                    // para no perder el `result` que ya llegó.
                    let mensaje = codificar_mensaje_usuario(siguiente)?;
                    match self.proceso.escribir_json(&mensaje).await {
                        Ok(()) => {
                            self.cola_seguimiento.pop_front();
                            self.turno_activo = true;
                        }
                        Err(e) => self.error_pendiente = Some(e),
                    }
                }
            }
            _ => {}
        }
        Ok(evento)
    }

    /// Registra una solicitud `can_use_tool` o la deniega de inmediato.
    async fn procesar_aprobacion(
        &mut self,
        sol: SolicitudAprobacion,
    ) -> Result<EventoClaude, ErrorClaude> {
        if self.aprobaciones.contains_key(&sol.request_id) {
            return Err(ErrorClaude::Protocolo(format!(
                "request_id de aprobación duplicado: {}",
                sol.request_id
            )));
        }
        // Fuera de turno, con el turno interrumpido o con una entrada enorme, la
        // solicitud no se retiene: se deniega de inmediato y se entrega como
        // rechazada (sin quedar pendiente de respuesta).
        let motivo = if !self.turno_activo || self.turno_interrumpido {
            Some("solicitud de aprobación fuera de turno".to_owned())
        } else {
            let bytes = serde_json::to_vec(&sol.entrada)?.len();
            (bytes > MAX_BYTES_ENTRADA_APROBACION).then(|| {
                format!(
                    "entrada de la herramienta demasiado grande ({bytes} bytes; máximo {MAX_BYTES_ENTRADA_APROBACION})"
                )
            })
        };
        if let Some(motivo) = motivo {
            let decision = DecisionAprobacion::Denegar {
                mensaje: motivo.clone(),
            };
            let respuesta = codificar_respuesta_aprobacion(&sol.request_id, &decision, None)?;
            self.proceso.escribir_json(&respuesta).await?;
            return Ok(EventoClaude::SolicitudAprobacionRechazada {
                solicitud: sol,
                motivo,
            });
        }
        // Sin hueco para registrarla, la solicitud se deniega: de otro modo el
        // CLI quedaría esperando una respuesta que nadie puede dar.
        if self.aprobaciones.len() >= MAX_APROBACIONES_PENDIENTES {
            let decision = DecisionAprobacion::Denegar {
                mensaje: format!(
                    "demasiadas aprobaciones pendientes (máximo {MAX_APROBACIONES_PENDIENTES})"
                ),
            };
            let respuesta = codificar_respuesta_aprobacion(&sol.request_id, &decision, None)?;
            // Best effort: si la escritura falla, el error que importa sigue
            // siendo el exceso de solicitudes.
            let _ = self.proceso.escribir_json(&respuesta).await;
            return Err(ErrorClaude::DemasiadasAprobaciones {
                maximo: MAX_APROBACIONES_PENDIENTES,
            });
        }
        self.aprobaciones
            .insert(sol.request_id.clone(), sol.entrada.clone());
        Ok(EventoClaude::SolicitudAprobacion(sol))
    }

    /// Responde a una solicitud de aprobación (`can_use_tool`) pendiente.
    pub async fn responder_aprobacion(
        &mut self,
        request_id: &str,
        decision: DecisionAprobacion,
    ) -> Result<(), ErrorClaude> {
        self.exigir_activa()?;
        let Some(original) = self.aprobaciones.get(request_id) else {
            return Err(ErrorClaude::AprobacionDesconocida(request_id.to_owned()));
        };
        let respuesta = codificar_respuesta_aprobacion(request_id, &decision, Some(original))?;
        // Se retira antes de escribir para impedir respuestas dobles aunque falle la E/S.
        self.aprobaciones.remove(request_id);
        self.proceso.escribir_json(&respuesta).await?;
        Ok(())
    }

    /// Interrumpe el turno activo mediante `control_request` (`interrupt`).
    ///
    /// Devuelve el `request_id` usado; el CLI confirma con un `control_response`
    /// y cierra el turno con un `result` de error.
    pub async fn interrumpir_turno(&mut self) -> Result<String, ErrorClaude> {
        self.exigir_activa()?;
        if !self.turno_activo {
            return Err(ErrorClaude::SinTurnoActivo);
        }
        let request_id = nuevo_request_id("int");
        let solicitud = codificar_interrupcion(&request_id)?;
        let escrito = self.proceso.escribir_json(&solicitud).await;
        // Las aprobaciones del turno interrumpido ya no se pueden responder:
        // se deniegan (best effort) para que el CLI no quede esperándolas.
        self.denegar_pendientes("turno interrumpido").await;
        escrito?;
        self.cola_seguimiento.clear();
        self.turno_interrumpido = true;
        Ok(request_id)
    }

    /// Deniega y descarta todas las aprobaciones pendientes; los errores de
    /// escritura se ignoran.
    async fn denegar_pendientes(&mut self, motivo: &str) {
        let pendientes: Vec<String> = self.aprobaciones.drain().map(|(id, _)| id).collect();
        for request_id in pendientes {
            let decision = DecisionAprobacion::Denegar {
                mensaje: motivo.to_owned(),
            };
            if let Ok(respuesta) = codificar_respuesta_aprobacion(&request_id, &decision, None) {
                let _ = self.proceso.escribir_json(&respuesta).await;
            }
        }
    }

    /// Cancela toda la sesión matando el árbol de procesos.
    pub async fn cancelar(&mut self) -> Result<Terminacion, ErrorClaude> {
        self.marcar_terminada();
        Ok(self.proceso.cancelar().await?)
    }

    /// Cierra stdin y espera la terminación ordenada del subproceso.
    pub async fn cerrar(&mut self) -> Result<Terminacion, ErrorClaude> {
        self.marcar_terminada();
        self.proceso.cerrar_stdin().await?;
        Ok(self.proceso.esperar().await?)
    }

    /// Identificador de sesión reportado por el CLI, si ya se recibió.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Indica si hay un turno actualmente en curso.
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
    /// terminal ni caracteres de control o de formato invisibles, salvo `\n` y `\t`.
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
    pub fn memoria(&self) -> Option<MemoriaProceso> {
        self.proceso.memoria()
    }

    /// Entrega (una sola vez) el error de escritura diferido, si existe.
    fn reportar_error_pendiente(&mut self) -> Result<(), ErrorClaude> {
        match self.error_pendiente.take() {
            Some(e) => Err(ErrorClaude::Io(e)),
            None => Ok(()),
        }
    }

    fn exigir_activa(&self) -> Result<(), ErrorClaude> {
        if self.terminada {
            Err(ErrorClaude::SesionTerminada)
        } else {
            Ok(())
        }
    }

    fn marcar_terminada(&mut self) {
        self.terminada = true;
        self.turno_activo = false;
        self.turno_interrumpido = false;
        self.cola_seguimiento.clear();
        self.aprobaciones.clear();
        self.error_pendiente = None;
    }
}

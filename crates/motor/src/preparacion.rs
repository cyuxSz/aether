//! Preparación del worktree nuevo de un hilo: copia de archivos no versionados
//! desde el checkout del usuario y comandos declarados en `.aether/setup.json`.
//!
//! Solo se ejecuta al crear el worktree y si el proyecto es de confianza. Los
//! comandos corren sin shell, con el worktree como directorio de trabajo, el
//! entorno en lista blanca de `aether-procesos`, plazo por comando (con kill del
//! árbol de procesos) y salida acotada.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aether_procesos::{Linea, Proceso, Spec, Terminacion, lanzar};
use serde_json::{Map, Value};

/// Ruta del archivo de preparación relativa a la raíz del repo.
pub const ARCHIVO_PREPARACION: &str = ".aether/setup.json";

/// Tamaño máximo del archivo de preparación (64 KiB).
pub const MAX_BYTES_ARCHIVO_PREPARACION: usize = 64 * 1024;

/// Tope de bytes conservados de stdout y de stderr de cada comando (64 KiB).
pub const MAX_BYTES_SALIDA_PREPARACION: usize = 64 * 1024;

/// Plazo de un comando cuando el archivo no indica uno.
pub const PLAZO_COMANDO_DEFECTO: Duration = Duration::from_secs(600);

/// Plazo máximo admitido para un comando.
pub const PLAZO_COMANDO_MAXIMO: Duration = Duration::from_secs(3600);

/// Máximo de comandos declarados.
pub const MAX_COMANDOS_PREPARACION: usize = 32;

/// Máximo de archivos a copiar.
pub const MAX_ARCHIVOS_COPIADOS: usize = 32;

/// Tamaño máximo de cada archivo copiado (1 MiB).
pub const MAX_BYTES_ARCHIVO_COPIADO: u64 = 1024 * 1024;

const AVISO: &str =
    "el worktree quedó creado y el siguiente mensaje continúa sin repetir la preparación";

/// Configuración validada de `.aether/setup.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigPreparacion {
    /// Rutas relativas a la raíz del repo, con `/` como separador.
    pub copiar: Vec<String>,
    /// Comandos a ejecutar en orden.
    pub comandos: Vec<ComandoPreparacion>,
}

/// Comando de preparación: programa y argumentos, sin shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComandoPreparacion {
    pub argv: Vec<String>,
    pub plazo: Duration,
}

/// Resultado de una preparación completada.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResultadoPreparacion {
    /// Rutas copiadas al worktree.
    pub copiados: Vec<String>,
    /// Rutas omitidas: el origen no existe o el destino ya existe.
    pub omitidos: Vec<String>,
    /// Resultado de cada comando ejecutado.
    pub comandos: Vec<ResultadoComando>,
}

/// Resultado de un comando de preparación.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResultadoComando {
    pub argv: Vec<String>,
    pub codigo: Option<i32>,
    /// Inicio de stdout, como máximo `MAX_BYTES_SALIDA_PREPARACION` bytes.
    pub stdout: String,
    /// Final de stderr, como máximo `MAX_BYTES_SALIDA_PREPARACION` bytes.
    pub stderr: String,
    /// Indica que stdout superó el tope y se descartó una parte.
    pub truncada: bool,
}

/// Errores de la preparación del worktree.
#[derive(Debug, thiserror::Error)]
pub enum ErrorPreparacion {
    /// El archivo de preparación no es válido; no se copió ni ejecutó nada.
    #[error("{ARCHIVO_PREPARACION} no es válido: {0}; {AVISO}")]
    Configuracion(String),
    /// No se pudo copiar un archivo al worktree.
    #[error("no se pudo copiar {ruta} al worktree: {motivo}; {AVISO}")]
    Copia { ruta: String, motivo: String },
    /// No se pudo lanzar un comando.
    #[error("no se pudo ejecutar el comando de preparación `{}`: {motivo}; {AVISO}", .argv.join(" "))]
    Lanzar { argv: Vec<String>, motivo: String },
    /// Un comando terminó con un código distinto de 0.
    #[error(
        "el comando de preparación `{}` falló ({}); {AVISO}",
        .comando.argv.join(" "),
        describir_codigo(.comando.codigo)
    )]
    Fallo { comando: Box<ResultadoComando> },
    /// Un comando superó su plazo y se terminó junto con sus procesos hijos.
    #[error(
        "el comando de preparación `{}` superó su plazo de {} s y se detuvo; {AVISO}",
        .comando.argv.join(" "),
        .plazo.as_secs()
    )]
    TiempoAgotado {
        comando: Box<ResultadoComando>,
        plazo: Duration,
    },
}

fn describir_codigo(codigo: Option<i32>) -> String {
    match codigo {
        Some(c) => format!("código {c}"),
        None => "sin código de salida".to_owned(),
    }
}

fn invalida(motivo: impl Into<String>) -> ErrorPreparacion {
    ErrorPreparacion::Configuracion(motivo.into())
}

impl ConfigPreparacion {
    /// Interpreta y valida el contenido de `.aether/setup.json`.
    pub fn desde_json(texto: &str) -> Result<Self, ErrorPreparacion> {
        if texto.len() > MAX_BYTES_ARCHIVO_PREPARACION {
            return Err(invalida(format!(
                "supera el tamaño máximo de {MAX_BYTES_ARCHIVO_PREPARACION} bytes"
            )));
        }
        let valor: Value =
            serde_json::from_str(texto).map_err(|e| invalida(format!("JSON inválido: {e}")))?;
        let Value::Object(raiz) = valor else {
            return Err(invalida("la raíz debe ser un objeto"));
        };
        solo_claves(&raiz, &["copiar", "comandos"], "la raíz")?;
        let copiar = match raiz.get("copiar") {
            None => Vec::new(),
            Some(v) => leer_copiar(v)?,
        };
        let comandos = match raiz.get("comandos") {
            None => Vec::new(),
            Some(v) => leer_comandos(v)?,
        };
        Ok(Self { copiar, comandos })
    }
}

fn solo_claves(
    obj: &Map<String, Value>,
    admitidas: &[&str],
    donde: &str,
) -> Result<(), ErrorPreparacion> {
    match obj.keys().find(|k| !admitidas.contains(&k.as_str())) {
        Some(k) => Err(invalida(format!("clave desconocida `{k}` en {donde}"))),
        None => Ok(()),
    }
}

fn leer_comandos(v: &Value) -> Result<Vec<ComandoPreparacion>, ErrorPreparacion> {
    let Value::Array(lista) = v else {
        return Err(invalida("`comandos` debe ser una lista"));
    };
    if lista.len() > MAX_COMANDOS_PREPARACION {
        return Err(invalida(format!(
            "`comandos` admite como máximo {MAX_COMANDOS_PREPARACION} elementos"
        )));
    }
    lista
        .iter()
        .enumerate()
        .map(|(i, c)| leer_comando(i, c))
        .collect()
}

fn leer_comando(i: usize, v: &Value) -> Result<ComandoPreparacion, ErrorPreparacion> {
    let donde = format!("el comando {}", i + 1);
    let Value::Object(obj) = v else {
        return Err(invalida(format!("{donde} debe ser un objeto")));
    };
    solo_claves(obj, &["argv", "plazo_segundos"], &donde)?;
    let Some(Value::Array(argv)) = obj.get("argv") else {
        return Err(invalida(format!("{donde} necesita `argv` como lista")));
    };
    if argv.is_empty() {
        return Err(invalida(format!("`argv` de {donde} está vacío")));
    }
    let argv = argv
        .iter()
        .map(|a| match a {
            Value::String(s) => Ok(s.clone()),
            _ => Err(invalida(format!("`argv` de {donde} solo admite cadenas"))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    validar_programa(&argv[0], &donde)?;
    let plazo = match obj.get("plazo_segundos") {
        None => PLAZO_COMANDO_DEFECTO,
        Some(p) => {
            let segundos = p
                .as_u64()
                .filter(|s| (1..=PLAZO_COMANDO_MAXIMO.as_secs()).contains(s))
                .ok_or_else(|| {
                    invalida(format!(
                        "`plazo_segundos` de {donde} debe ser un entero entre 1 y {}",
                        PLAZO_COMANDO_MAXIMO.as_secs()
                    ))
                })?;
            Duration::from_secs(segundos)
        }
    };
    Ok(ComandoPreparacion { argv, plazo })
}

/// El programa es un nombre sin separadores (se busca en el PATH) o una ruta
/// absoluta; nunca una ruta relativa al repo. En Windows la ruta absoluta debe
/// ser de unidad (`C:\...`): se rechazan las relativas a unidad (`C:setup.exe`),
/// las UNC (`\\servidor\...`) y las de dispositivo o verbatim (`\\?\`, `\\.\`).
fn validar_programa(programa: &str, donde: &str) -> Result<(), ErrorPreparacion> {
    if programa.is_empty() || programa.contains('\0') {
        return Err(invalida(format!(
            "el programa de {donde} está vacío o no es válido"
        )));
    }
    let con_separador = programa.contains('/') || programa.contains('\\');
    let valido = if con_separador {
        Path::new(programa).is_absolute() && (!cfg!(windows) || ruta_de_unidad(programa))
    } else {
        !cfg!(windows) || !programa.contains(':')
    };
    if !valido {
        return Err(invalida(format!(
            "el programa `{programa}` de {donde} debe ser un nombre del PATH o una ruta absoluta"
        )));
    }
    Ok(())
}

/// `C:\resto` o `C:/resto` con una letra de unidad y sin más `:` (flujos
/// alternos NTFS). Excluye UNC, `\\?\` y `\\.\`.
fn ruta_de_unidad(programa: &str) -> bool {
    let b = programa.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/')
        && !programa[2..].contains(':')
}

fn leer_copiar(v: &Value) -> Result<Vec<String>, ErrorPreparacion> {
    let Value::Array(lista) = v else {
        return Err(invalida("`copiar` debe ser una lista"));
    };
    if lista.len() > MAX_ARCHIVOS_COPIADOS {
        return Err(invalida(format!(
            "`copiar` admite como máximo {MAX_ARCHIVOS_COPIADOS} rutas"
        )));
    }
    let mut vistas = HashSet::new();
    let mut rutas = Vec::with_capacity(lista.len());
    for r in lista {
        let Value::String(r) = r else {
            return Err(invalida("`copiar` solo admite cadenas"));
        };
        let ruta = normalizar_ruta_copia(r)?;
        if !vistas.insert(ruta.to_lowercase()) {
            return Err(invalida(format!(
                "la ruta `{ruta}` de `copiar` está repetida"
            )));
        }
        rutas.push(ruta);
    }
    Ok(rutas)
}

/// Normaliza una ruta de `copiar` a `/` y rechaza cualquier forma que pueda
/// salir de la raíz del repo o tocar `.git`.
fn normalizar_ruta_copia(ruta: &str) -> Result<String, ErrorPreparacion> {
    let rechazo = |motivo: &str| invalida(format!("la ruta `{ruta}` de `copiar` {motivo}"));
    if ruta.is_empty() {
        return Err(invalida("`copiar` no admite rutas vacías"));
    }
    if ruta.contains(':') || ruta.contains('\0') {
        return Err(rechazo("no puede contener `:`"));
    }
    let normal = ruta.replace('\\', "/");
    if normal.starts_with('/') {
        return Err(rechazo("debe ser relativa a la raíz del repo"));
    }
    let componentes: Vec<&str> = normal.split('/').collect();
    for c in &componentes {
        if c.is_empty() || *c == "." || *c == ".." {
            return Err(rechazo("no puede tener componentes vacíos, `.` ni `..`"));
        }
        // Windows ignora puntos y espacios finales: `.git.` equivaldría a `.git`.
        if c.ends_with('.') || c.ends_with(' ') {
            return Err(rechazo(
                "no puede tener componentes que terminen en punto o espacio",
            ));
        }
    }
    if componentes.iter().any(|c| es_nombre_git(c)) {
        return Err(rechazo("no puede tocar `.git`"));
    }
    Ok(normal)
}

/// `.git` sin distinguir mayúsculas y, en Windows, los nombres cortos 8.3 que
/// pueden apuntar a `.git` (`GIT~1`, ...).
fn es_nombre_git(componente: &str) -> bool {
    if componente.eq_ignore_ascii_case(".git") {
        return true;
    }
    cfg!(windows)
        && componente
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("git~"))
}

/// Indica si `ruta` (bajo `raiz`) pasa por un componente `.git`.
fn pasa_por_git(ruta: &Path, raiz: &Path) -> bool {
    ruta.strip_prefix(raiz).map_or(true, |resto| {
        resto
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    })
}

// ---------- lectura del archivo ----------

/// Indica si la entrada es un enlace simbólico o cualquier punto de reanálisis
/// (uniones incluidas en Windows).
fn es_enlace(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Estado de una ruta bajo una raíz, recorriendo cada componente sin seguir enlaces.
enum EstadoRuta {
    /// Algún componente no existe.
    Ausente,
    /// Todos los componentes existen y ninguno es enlace; metadatos del último.
    Existe(fs::Metadata),
}

/// Recorre `componentes` bajo `raiz`; falla si alguno es un enlace o una unión.
fn recorrer(raiz: &Path, componentes: &[&str]) -> Result<EstadoRuta, String> {
    let mut actual = raiz.to_path_buf();
    let mut ultima = None;
    for c in componentes {
        actual.push(c);
        match fs::symlink_metadata(&actual) {
            Ok(meta) => {
                if es_enlace(&meta) {
                    return Err(format!("{} es un enlace", actual.display()));
                }
                ultima = Some(meta);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(EstadoRuta::Ausente),
            Err(e) => return Err(format!("no se pudo consultar {}: {e}", actual.display())),
        }
    }
    ultima
        .map(EstadoRuta::Existe)
        .ok_or_else(|| "ruta vacía".to_owned())
}

/// Lee el archivo de preparación versionado del worktree. `None` si no existe.
fn leer_archivo(raiz_worktree: &Path) -> Result<Option<ConfigPreparacion>, ErrorPreparacion> {
    let componentes: Vec<&str> = ARCHIVO_PREPARACION.split('/').collect();
    let meta = match recorrer(raiz_worktree, &componentes).map_err(invalida)? {
        EstadoRuta::Ausente => return Ok(None),
        EstadoRuta::Existe(meta) => meta,
    };
    if !meta.is_file() {
        return Err(invalida("no es un archivo regular"));
    }
    if meta.len() > MAX_BYTES_ARCHIVO_PREPARACION as u64 {
        return Err(invalida(format!(
            "supera el tamaño máximo de {MAX_BYTES_ARCHIVO_PREPARACION} bytes"
        )));
    }
    let ruta = componentes
        .iter()
        .fold(raiz_worktree.to_path_buf(), |r, c| r.join(c));
    let mut bytes = Vec::new();
    fs::File::open(&ruta)
        .and_then(|f| {
            f.take(MAX_BYTES_ARCHIVO_PREPARACION as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|e| invalida(format!("no se pudo leer: {e}")))?;
    let texto = String::from_utf8(bytes).map_err(|_| invalida("no es UTF-8 válido"))?;
    ConfigPreparacion::desde_json(&texto).map(Some)
}

// ---------- copia ----------

/// Copia comprobada y lista para hacerse.
struct CopiaPlaneada {
    ruta: String,
    origen: PathBuf,
    destino: PathBuf,
}

fn error_copia(ruta: &str, motivo: impl Into<String>) -> ErrorPreparacion {
    ErrorPreparacion::Copia {
        ruta: ruta.to_owned(),
        motivo: motivo.into(),
    }
}

/// Raíz canónica del checkout, contra la que se comprueba cada origen.
fn raiz_canonica(raiz_checkout: &Path) -> Result<PathBuf, ErrorPreparacion> {
    fs::canonicalize(raiz_checkout).map_err(|e| {
        error_copia(
            "",
            format!("no se pudo resolver {}: {e}", raiz_checkout.display()),
        )
    })
}

/// Comprueba todas las copias antes de hacer ninguna. Devuelve las copias a
/// hacer y las rutas omitidas.
fn planear_copias(
    rutas: &[String],
    raiz_checkout: &Path,
    raiz_worktree: &Path,
) -> Result<(Vec<CopiaPlaneada>, Vec<String>), ErrorPreparacion> {
    let raiz_canonica = raiz_canonica(raiz_checkout)?;
    let mut repo_worktree = None;
    let mut planeadas = Vec::new();
    let mut omitidos = Vec::new();
    for ruta in rutas {
        let componentes: Vec<&str> = ruta.split('/').collect();
        let meta_origen =
            match recorrer(raiz_checkout, &componentes).map_err(|m| error_copia(ruta, m))? {
                EstadoRuta::Ausente => {
                    omitidos.push(ruta.clone());
                    continue;
                }
                EstadoRuta::Existe(meta) => meta,
            };
        match recorrer(raiz_worktree, &componentes).map_err(|m| error_copia(ruta, m))? {
            EstadoRuta::Existe(_) => {
                omitidos.push(ruta.clone());
                continue;
            }
            EstadoRuta::Ausente => {}
        }
        let origen = componentes
            .iter()
            .fold(raiz_checkout.to_path_buf(), |r, c| r.join(c));
        let destino = componentes
            .iter()
            .fold(raiz_worktree.to_path_buf(), |r, c| r.join(c));
        let canonica = fs::canonicalize(&origen)
            .map_err(|e| error_copia(ruta, format!("no se pudo resolver el origen: {e}")))?;
        if !canonica.starts_with(&raiz_canonica) {
            return Err(error_copia(ruta, "el origen queda fuera del repositorio"));
        }
        if pasa_por_git(&canonica, &raiz_canonica) {
            return Err(error_copia(ruta, "el origen está dentro de `.git`"));
        }
        if !meta_origen.is_file() {
            return Err(error_copia(ruta, "el origen no es un archivo regular"));
        }
        if meta_origen.len() > MAX_BYTES_ARCHIVO_COPIADO {
            return Err(error_copia(
                ruta,
                format!("supera el tamaño máximo de {MAX_BYTES_ARCHIVO_COPIADO} bytes"),
            ));
        }
        // Lo copiado entra en los checkpoints y en lo que se publica salvo que
        // git lo ignore: solo se copian archivos ignorados en el worktree.
        let repo = match &repo_worktree {
            Some(r) => r,
            None => repo_worktree.insert(aether_git::Repo::abrir(raiz_worktree).map_err(|e| {
                error_copia(
                    ruta,
                    format!("no se pudo abrir el repositorio del worktree: {e}"),
                )
            })?),
        };
        let ignorada = repo
            .esta_ignorada(Path::new(ruta))
            .map_err(|e| error_copia(ruta, format!("no se pudo consultar .gitignore: {e}")))?;
        if !ignorada {
            return Err(error_copia(
                ruta,
                "git no lo ignora en el worktree y acabaría en los checkpoints y en lo \
                 publicado; añádelo a .gitignore",
            ));
        }
        planeadas.push(CopiaPlaneada {
            ruta: ruta.clone(),
            origen,
            destino,
        });
    }
    Ok((planeadas, omitidos))
}

/// Abre el origen y comprueba con los metadatos del archivo abierto que es un
/// archivo regular, que su ruta canónica sigue dentro de la raíz (fuera de
/// `.git`) y que es el mismo archivo que hay en esa ruta canónica. Cierra la
/// ventana entre la comprobación de `planear_copias` y la apertura.
fn abrir_origen(
    copia: &CopiaPlaneada,
    raiz_canonica: &Path,
) -> Result<(fs::File, fs::Metadata), ErrorPreparacion> {
    let ruta = copia.ruta.as_str();
    let mut opciones = fs::OpenOptions::new();
    opciones.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Abre el punto de reanálisis en lugar de seguirlo y no comparte el
        // borrado: mientras está abierto no se puede renombrar ni reemplazar el
        // archivo ni las carpetas que lo contienen.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        opciones
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let archivo = opciones
        .open(&copia.origen)
        .map_err(|e| error_copia(ruta, format!("no se pudo abrir el origen: {e}")))?;
    let meta = archivo
        .metadata()
        .map_err(|e| error_copia(ruta, format!("no se pudo consultar el origen: {e}")))?;
    if !meta.is_file() || es_enlace(&meta) {
        return Err(error_copia(ruta, "el origen no es un archivo regular"));
    }
    let canonica = fs::canonicalize(&copia.origen)
        .map_err(|e| error_copia(ruta, format!("no se pudo resolver el origen: {e}")))?;
    if !canonica.starts_with(raiz_canonica) || pasa_por_git(&canonica, raiz_canonica) {
        return Err(error_copia(ruta, "el origen queda fuera del repositorio"));
    }
    let meta_canonica = fs::metadata(&canonica)
        .map_err(|e| error_copia(ruta, format!("no se pudo consultar el origen: {e}")))?;
    if !mismo_archivo(&meta, &meta_canonica) {
        return Err(error_copia(
            ruta,
            "el origen cambió mientras se comprobaba; no se copió",
        ));
    }
    Ok((archivo, meta))
}

/// Indica si dos metadatos corresponden al mismo archivo.
fn mismo_archivo(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        // Sin identificador de archivo estable en std: se comparan atributos,
        // fechas y tamaño. El archivo abierto no se puede mover (ver `abrir_origen`).
        use std::os::windows::fs::MetadataExt;
        a.file_attributes() == b.file_attributes()
            && a.creation_time() == b.creation_time()
            && a.last_write_time() == b.last_write_time()
            && a.file_size() == b.file_size()
    }
    #[cfg(not(any(unix, windows)))]
    {
        a.len() == b.len() && a.modified().ok() == b.modified().ok()
    }
}

/// Crea el destino sin sobrescribir. En Unix nace con 0600 y después recibe
/// los permisos del origen (como mucho los del origen; 0600 si no se conocen).
fn crear_destino(destino: &Path, meta_origen: Option<&fs::Metadata>) -> io::Result<fs::File> {
    let mut opciones = fs::OpenOptions::new();
    opciones.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opciones.mode(0o600);
    }
    let archivo = opciones.open(destino)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let modo = meta_origen.map_or(0o600, |m| m.permissions().mode() & 0o777);
        archivo.set_permissions(fs::Permissions::from_mode(modo))?;
    }
    #[cfg(not(unix))]
    let _ = meta_origen;
    Ok(archivo)
}

/// Copia un archivo sin sobrescribir el destino y con el tope de tamaño.
fn copiar_archivo(copia: &CopiaPlaneada, raiz_canonica: &Path) -> Result<(), ErrorPreparacion> {
    let ruta = copia.ruta.as_str();
    let (archivo_origen, meta_origen) = abrir_origen(copia, raiz_canonica)?;
    let mut datos = Vec::new();
    archivo_origen
        .take(MAX_BYTES_ARCHIVO_COPIADO + 1)
        .read_to_end(&mut datos)
        .map_err(|e| error_copia(ruta, format!("no se pudo leer el origen: {e}")))?;
    if datos.len() as u64 > MAX_BYTES_ARCHIVO_COPIADO {
        return Err(error_copia(
            ruta,
            format!("supera el tamaño máximo de {MAX_BYTES_ARCHIVO_COPIADO} bytes"),
        ));
    }
    if let Some(padre) = copia.destino.parent() {
        fs::create_dir_all(padre)
            .map_err(|e| error_copia(ruta, format!("no se pudo crear la carpeta: {e}")))?;
    }
    let mut archivo = crear_destino(&copia.destino, Some(&meta_origen))
        .map_err(|e| error_copia(ruta, format!("no se pudo crear el destino: {e}")))?;
    archivo
        .write_all(&datos)
        .map_err(|e| error_copia(ruta, format!("no se pudo escribir el destino: {e}")))
}

// ---------- comandos ----------

/// Final de `texto` con como máximo `max` bytes, cortado en un límite de carácter.
fn final_acotado(texto: String, max: usize) -> String {
    if texto.len() <= max {
        return texto;
    }
    let mut inicio = texto.len() - max;
    while !texto.is_char_boundary(inicio) {
        inicio += 1;
    }
    texto[inicio..].to_owned()
}

/// Lee stdout hasta el final y espera la terminación del proceso.
async fn leer_hasta_terminar(
    proceso: &mut Proceso,
    stdout: &mut String,
    truncada: &mut bool,
) -> io::Result<Terminacion> {
    while let Some(linea) = proceso.siguiente_linea().await {
        let texto = match linea {
            Linea::Json(v) => v.to_string(),
            Linea::Cruda(s) => s,
            Linea::Truncada { .. } => {
                *truncada = true;
                continue;
            }
        };
        if *truncada || stdout.len() + texto.len() + 1 > MAX_BYTES_SALIDA_PREPARACION {
            *truncada = true;
            continue;
        }
        stdout.push_str(&texto);
        stdout.push('\n');
    }
    proceso.esperar().await
}

async fn ejecutar_comando(
    comando: &ComandoPreparacion,
    raiz_worktree: &Path,
) -> Result<ResultadoComando, ErrorPreparacion> {
    let argv = comando.argv.clone();
    let spec = Spec::new(&argv[0])
        .args(&argv[1..])
        .cwd(raiz_worktree)
        .capacidad_stderr(MAX_BYTES_SALIDA_PREPARACION)
        .max_bytes_linea(MAX_BYTES_SALIDA_PREPARACION);
    let mut proceso = lanzar(spec).map_err(|e| ErrorPreparacion::Lanzar {
        argv: argv.clone(),
        motivo: e.to_string(),
    })?;
    // `cerrar_stdin` suelta el extremo aunque falle: el hijo ve EOF igual.
    let _ = proceso.cerrar_stdin().await;
    let mut stdout = String::new();
    let mut truncada = false;
    let espera = tokio::time::timeout(
        comando.plazo,
        leer_hasta_terminar(&mut proceso, &mut stdout, &mut truncada),
    )
    .await;
    let (terminacion, agotado) = match espera {
        Ok(Ok(t)) => (Some(t), false),
        Ok(Err(e)) => {
            let _ = proceso.cancelar().await;
            return Err(ErrorPreparacion::Lanzar {
                argv,
                motivo: format!("no se pudo esperar su terminación: {e}"),
            });
        }
        Err(_) => (proceso.cancelar().await.ok(), true),
    };
    let resultado = ResultadoComando {
        argv,
        codigo: terminacion.and_then(|t| t.codigo),
        stdout,
        stderr: final_acotado(proceso.stderr_reciente(), MAX_BYTES_SALIDA_PREPARACION),
        truncada,
    };
    if agotado {
        return Err(ErrorPreparacion::TiempoAgotado {
            comando: Box::new(resultado),
            plazo: comando.plazo,
        });
    }
    if !terminacion.is_some_and(|t| t.exito()) {
        return Err(ErrorPreparacion::Fallo {
            comando: Box::new(resultado),
        });
    }
    Ok(resultado)
}

/// Prepara un worktree recién creado: lee su `.aether/setup.json` versionado,
/// copia los archivos desde el checkout y ejecuta los comandos en orden.
///
/// Devuelve `None` si el worktree no tiene archivo de preparación.
pub(crate) async fn preparar_worktree(
    raiz_checkout: &Path,
    raiz_worktree: &Path,
) -> Result<Option<ResultadoPreparacion>, ErrorPreparacion> {
    let Some(config) = leer_archivo(raiz_worktree)? else {
        return Ok(None);
    };
    let (planeadas, omitidos) = planear_copias(&config.copiar, raiz_checkout, raiz_worktree)?;
    let raiz_canonica = raiz_canonica(raiz_checkout)?;
    let mut resultado = ResultadoPreparacion {
        omitidos,
        ..ResultadoPreparacion::default()
    };
    for copia in &planeadas {
        copiar_archivo(copia, &raiz_canonica)?;
        resultado.copiados.push(copia.ruta.clone());
    }
    for comando in &config.comandos {
        let r = ejecutar_comando(comando, raiz_worktree).await?;
        resultado.comandos.push(r);
    }
    Ok(resultado.into())
}

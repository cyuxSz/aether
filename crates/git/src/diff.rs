use crate::comando::{IndiceTemporal, args, git_con_indice};
use crate::error::GitError;
use crate::validar::validar_base;
use crate::worktree::Repo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstadoArchivo {
    Anadido,
    Modificado,
    Borrado,
    Renombrado,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LineaDiff {
    Contexto(String),
    Anadida(String),
    Borrada(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hunk {
    pub inicio_viejo: u32,
    pub lineas_viejo: u32,
    pub inicio_nuevo: u32,
    pub lineas_nuevo: u32,
    pub seccion: String,
    pub lineas: Vec<LineaDiff>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArchivoDiff {
    pub ruta: String,
    pub ruta_anterior: Option<String>,
    pub estado: EstadoArchivo,
    pub binario: bool,
    pub hunks: Vec<Hunk>,
    pub anadidas: usize,
    pub borradas: usize,
}

/// Ruta de la cabecera `diff --git a/X b/Y` (ambigua con espacios salvo que X == Y).
fn ruta_de_cabecera(resto: &str) -> String {
    let n = resto.len();
    if n >= 5 && (n - 5).is_multiple_of(2) {
        let p = (n - 5) / 2;
        if let (Some(a), Some(b)) = (resto.get(..2 + p), resto.get(3 + p..))
            && a.starts_with("a/")
            && b.starts_with("b/")
            && a[2..] == b[2..]
        {
            return b[2..].to_string();
        }
    }
    match resto.find(" b/") {
        Some(i) => resto[i + 3..].to_string(),
        None => resto.to_string(),
    }
}

fn parsear_rango(t: &str) -> Option<(u32, u32)> {
    let t = t.trim_start_matches(['-', '+']);
    match t.split_once(',') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => Some((t.parse().ok()?, 1)),
    }
}

fn parsear_hunk(linea: &str) -> Option<Hunk> {
    let resto = linea.strip_prefix("@@ ")?;
    let fin = resto.find(" @@")?;
    let mut partes = resto[..fin].split_whitespace();
    let (inicio_viejo, lineas_viejo) = parsear_rango(partes.next()?)?;
    let (inicio_nuevo, lineas_nuevo) = parsear_rango(partes.next()?)?;
    let seccion = &resto[fin + 3..];
    Some(Hunk {
        inicio_viejo,
        lineas_viejo,
        inicio_nuevo,
        lineas_nuevo,
        seccion: seccion.strip_prefix(' ').unwrap_or(seccion).to_string(),
        lineas: Vec::new(),
    })
}

/// Parsea la salida de `git diff` (unificado) en archivos, hunks y líneas.
pub fn parsear_diff(texto: &str) -> Vec<ArchivoDiff> {
    let mut archivos: Vec<ArchivoDiff> = Vec::new();
    let mut lineas: Vec<&str> = texto.split('\n').collect();
    if lineas.last() == Some(&"") {
        lineas.pop();
    }
    for linea in lineas {
        if let Some(resto) = linea.strip_prefix("diff --git ") {
            archivos.push(ArchivoDiff {
                ruta: ruta_de_cabecera(resto),
                ruta_anterior: None,
                estado: EstadoArchivo::Modificado,
                binario: false,
                hunks: Vec::new(),
                anadidas: 0,
                borradas: 0,
            });
            continue;
        }
        let Some(a) = archivos.last_mut() else {
            continue;
        };
        if let Some(h) = parsear_hunk(linea) {
            a.hunks.push(h);
        } else if let Some(h) = a.hunks.last_mut() {
            // Dentro de un hunk: cada línea lleva su prefijo.
            if let Some(t) = linea.strip_prefix('+') {
                h.lineas.push(LineaDiff::Anadida(t.to_string()));
                a.anadidas += 1;
            } else if let Some(t) = linea.strip_prefix('-') {
                h.lineas.push(LineaDiff::Borrada(t.to_string()));
                a.borradas += 1;
            } else if let Some(t) = linea.strip_prefix(' ') {
                h.lineas.push(LineaDiff::Contexto(t.to_string()));
            } else if linea.is_empty() {
                h.lineas.push(LineaDiff::Contexto(String::new()));
            }
        } else if linea.starts_with("new file mode") {
            a.estado = EstadoArchivo::Anadido;
        } else if linea.starts_with("deleted file mode") {
            a.estado = EstadoArchivo::Borrado;
        } else if let Some(r) = linea.strip_prefix("rename from ") {
            a.estado = EstadoArchivo::Renombrado;
            a.ruta_anterior = Some(r.to_string());
        } else if let Some(r) = linea.strip_prefix("rename to ") {
            a.ruta = r.to_string();
        } else if linea.starts_with("Binary files ") || linea.starts_with("GIT binary patch") {
            a.binario = true;
        }
    }
    archivos
}

impl Repo {
    /// Árbol de trabajo actual contra `base` (incluye sin seguimiento, respeta `.gitignore`),
    /// con un índice temporal: el índice del usuario no se toca.
    pub fn diff(&self, base: &str) -> Result<Vec<ArchivoDiff>, GitError> {
        validar_base(base)?;
        let indice = IndiceTemporal::nuevo()?;
        let i = indice.ruta();
        git_con_indice(&self.raiz, i, &args!["read-tree", "HEAD"])?;
        git_con_indice(&self.raiz, i, &args!["add", "-A"])?;
        let salida = git_con_indice(
            &self.raiz,
            i,
            &args![
                "diff",
                "--cached",
                "--no-color",
                "--no-ext-diff",
                "-M",
                base,
                "--"
            ],
        )?;
        Ok(parsear_diff(&salida))
    }
}

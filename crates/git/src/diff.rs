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

/// Decodifica un token entre comillas de git (escapes C y octales `\NNN` en bytes UTF-8).
/// Devuelve el texto y lo que queda tras la comilla de cierre; `None` si no es válido.
fn desentrecomillar(texto: &str) -> Option<(String, &str)> {
    let bytes = texto.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut salida: Vec<u8> = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                return Some((
                    String::from_utf8_lossy(&salida).into_owned(),
                    &texto[i + 1..],
                ));
            }
            b'\\' => {
                i += 1;
                let c = *bytes.get(i)?;
                match c {
                    b'a' => salida.push(7),
                    b'b' => salida.push(8),
                    b't' => salida.push(b'\t'),
                    b'n' => salida.push(b'\n'),
                    b'v' => salida.push(11),
                    b'f' => salida.push(12),
                    b'r' => salida.push(b'\r'),
                    b'"' | b'\\' => salida.push(c),
                    b'0'..=b'3' => {
                        let digitos = bytes.get(i..i + 3)?;
                        if !digitos.iter().all(|d| (b'0'..=b'7').contains(d)) {
                            return None;
                        }
                        let v = digitos
                            .iter()
                            .fold(0u32, |acc, d| acc * 8 + u32::from(d - b'0'));
                        salida.push(u8::try_from(v).ok()?);
                        i += 2;
                    }
                    _ => return None,
                }
                i += 1;
            }
            c => {
                salida.push(c);
                i += 1;
            }
        }
    }
    None
}

/// Ruta de un `rename from/to`: entre comillas o literal.
fn ruta_literal(r: &str) -> String {
    match desentrecomillar(r) {
        Some((ruta, "")) => ruta,
        _ => r.to_string(),
    }
}

/// Quita el prefijo `b/` de la ruta de destino.
fn sin_prefijo_b(ruta: String) -> String {
    match ruta.strip_prefix("b/") {
        Some(r) => r.to_string(),
        None => ruta,
    }
}

/// Ruta de la cabecera `diff --git a/X b/Y` (ambigua con espacios salvo que X == Y);
/// admite rutas entre comillas.
fn ruta_de_cabecera(resto: &str) -> String {
    if resto.starts_with('"') {
        if let Some((_, tras)) = desentrecomillar(resto) {
            let tras = tras.strip_prefix(' ').unwrap_or(tras);
            return sin_prefijo_b(ruta_literal(tras));
        }
    } else if resto.ends_with('"')
        && let Some(i) = resto.find(" \"b/")
        && let Some((b, "")) = desentrecomillar(&resto[i + 1..])
    {
        return sin_prefijo_b(b);
    }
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
            a.ruta_anterior = Some(ruta_literal(r));
        } else if let Some(r) = linea.strip_prefix("rename to ") {
            a.ruta = ruta_literal(r);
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
                "-c",
                "diff.mnemonicPrefix=false",
                "-c",
                "diff.noprefix=false",
                "diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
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

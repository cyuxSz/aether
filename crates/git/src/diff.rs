use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::comando::{IndiceTemporal, args, bytes_a_ruta, git_bytes};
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
    /// Marcador `\ No newline at end of file`: la línea anterior del hunk no termina en salto
    /// de línea. No cuenta como añadida, borrada ni contexto.
    SinSaltoFinal,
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
    /// Ruta sin pérdida: en Unix conserva bytes que no son UTF-8.
    pub ruta: PathBuf,
    pub ruta_anterior: Option<PathBuf>,
    pub estado: EstadoArchivo,
    pub binario: bool,
    pub hunks: Vec<Hunk>,
    pub anadidas: usize,
    pub borradas: usize,
}

/// Decodifica un token entre comillas de git (escapes C y octales `\NNN`) a sus bytes.
/// Devuelve los bytes y lo que queda tras la comilla de cierre; `None` si no es válido.
fn desentrecomillar(texto: &str) -> Option<(Vec<u8>, &str)> {
    let bytes = texto.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut salida: Vec<u8> = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                return Some((salida, &texto[i + 1..]));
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
fn ruta_literal(r: &str) -> Vec<u8> {
    match desentrecomillar(r) {
        Some((ruta, "")) => ruta,
        _ => r.as_bytes().to_vec(),
    }
}

/// Quita el prefijo `b/` de la ruta de destino.
fn sin_prefijo_b(ruta: Vec<u8>) -> Vec<u8> {
    match ruta.strip_prefix(b"b/") {
        Some(r) => r.to_vec(),
        None => ruta,
    }
}

/// Bytes de ruta a `PathBuf` sin pérdida (en Windows git emite UTF-8).
fn a_ruta(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Ruta de la cabecera `diff --git a/X b/Y` (ambigua con espacios salvo que X == Y);
/// admite rutas entre comillas.
fn ruta_de_cabecera(resto: &str) -> Vec<u8> {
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
            return b.as_bytes()[2..].to_vec();
        }
    }
    match resto.find(" b/") {
        Some(i) => resto.as_bytes()[i + 3..].to_vec(),
        None => resto.as_bytes().to_vec(),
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
                ruta: a_ruta(ruta_de_cabecera(resto)),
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
            } else if linea.starts_with('\\') {
                h.lineas.push(LineaDiff::SinSaltoFinal);
            } else if linea.is_empty() {
                h.lineas.push(LineaDiff::Contexto(String::new()));
            }
        } else if linea.starts_with("new file mode") {
            a.estado = EstadoArchivo::Anadido;
        } else if linea.starts_with("deleted file mode") {
            a.estado = EstadoArchivo::Borrado;
        } else if let Some(r) = linea.strip_prefix("rename from ") {
            a.estado = EstadoArchivo::Renombrado;
            a.ruta_anterior = Some(a_ruta(ruta_literal(r)));
        } else if let Some(r) = linea.strip_prefix("rename to ") {
            a.ruta = a_ruta(ruta_literal(r));
        } else if linea.starts_with("Binary files ") || linea.starts_with("GIT binary patch") {
            a.binario = true;
        }
    }
    archivos
}

/// Divide una salida terminada en NUL en sus campos no vacíos.
fn campos_nul(salida: &[u8]) -> Vec<&[u8]> {
    salida
        .split(|b| *b == 0)
        .filter(|c| !c.is_empty())
        .collect()
}

/// Antepone la config que desactiva el sparse-checkout a los argumentos de un comando.
fn sin_sparse<const N: usize>(resto: [OsString; N]) -> Vec<OsString> {
    let mut a = Vec::from(args![
        "-c",
        "core.sparseCheckout=false",
        "-c",
        "index.sparse=false"
    ]);
    a.extend(resto);
    a
}

/// Rutas por invocación de `update-index`, para no exceder el límite de la línea de comandos.
const RUTAS_POR_LOTE: usize = 128;

impl Repo {
    /// Directorio de objetos del repo (compartido entre worktrees).
    fn directorio_objetos(&self) -> Result<PathBuf, GitError> {
        let salida = git_bytes(&self.raiz, &args!["rev-parse", "--git-common-dir"])?;
        let comun = salida.strip_suffix(b"\n").unwrap_or(&salida);
        let comun = comun.strip_suffix(b"\r").unwrap_or(comun);
        // Una ruta relativa se interpreta desde la raíz; una absoluta la reemplaza.
        Ok(self.raiz.join(bytes_a_ruta(comun)?).join("objects"))
    }

    /// Deja en el índice temporal (parte de HEAD) el árbol de trabajo actual: sin seguimiento
    /// incluido, ignorados fuera salvo los que el usuario forzó a seguimiento, sin repos
    /// anidados sin commits y respetando los archivos ausentes por sparse-checkout.
    fn preparar_instantanea(&self, indice: &IndiceTemporal) -> Result<(), GitError> {
        // Sin sparse-checkout en todo el staging: el cono ni marca como skip-worktree lo que
        // deja fuera ni descarta lo materializado y editado ahí. Los ausentes se marcan abajo.
        indice.git(&self.raiz, &sin_sparse(args!["read-tree", "HEAD"]))?;
        let en_head = indice.git_bytes(&self.raiz, &args!["ls-files", "-z"])?;
        let en_head: HashSet<&[u8]> = campos_nul(&en_head).into_iter().collect();

        // Índice real del usuario (solo lectura): forzados a seguimiento y sparse-checkout.
        let del_usuario = git_bytes(&self.raiz, &args!["ls-files", "-z", "-t"])?;
        let mut nuevos_en_indice: Vec<&[u8]> = Vec::new();
        let mut ausentes_sparse: Vec<&[u8]> = Vec::new();
        let mut vistos: HashSet<&[u8]> = HashSet::new();
        for campo in campos_nul(&del_usuario) {
            let (Some(etiqueta), Some(ruta)) = (campo.first(), campo.get(2..)) else {
                continue;
            };
            if !vistos.insert(ruta) {
                continue;
            }
            if !en_head.contains(ruta) {
                if self.apto_para_update_index(ruta)? {
                    nuevos_en_indice.push(ruta);
                }
            } else if *etiqueta == b'S' && !self.existe_en_arbol(ruta)? {
                // Fuera del cono y sin materializar: no es un borrado.
                ausentes_sparse.push(ruta);
            }
        }
        for lote in ausentes_sparse.chunks(RUTAS_POR_LOTE) {
            let mut a = Vec::from(args!["update-index", "--skip-worktree", "--"]);
            for r in lote {
                a.push(bytes_a_ruta(r)?.into_os_string());
            }
            indice.git(&self.raiz, &a)?;
        }

        // Los ignorados que el usuario forzó a seguimiento (sin commit aún) no los toma
        // `add -A`: se leen del árbol de trabajo con rutas explícitas.
        for lote in nuevos_en_indice.chunks(RUTAS_POR_LOTE) {
            let mut a = sin_sparse(args!["update-index", "--add", "--remove", "--"]);
            for r in lote {
                a.push(bytes_a_ruta(r)?.into_os_string());
            }
            indice.git(&self.raiz, &a)?;
        }

        let mut a = sin_sparse(args!["add", "-A", "--", "."]);
        for r in self.repos_anidados_sin_commits()? {
            let mut p = OsString::from(":(exclude,literal)");
            p.push(r.into_os_string());
            a.push(p);
        }
        indice.git(&self.raiz, &a)?;
        Ok(())
    }

    /// Indica si `update-index --add --remove` puede procesar la ruta: no existe (se quita),
    /// o es un archivo o symlink sin ningún padre symlink. Los directorios normales los cubre
    /// `add -A`, y con un padre symlink o un directorio `update-index` abortaría.
    fn apto_para_update_index(&self, ruta: &[u8]) -> Result<bool, GitError> {
        let relativa = bytes_a_ruta(ruta)?;
        let mut actual = self.raiz.clone();
        let componentes: Vec<_> = relativa.components().collect();
        for (i, c) in componentes.iter().enumerate() {
            actual.push(c);
            match std::fs::symlink_metadata(&actual) {
                Err(_) => return Ok(true),
                Ok(m) if i + 1 == componentes.len() => return Ok(!m.is_dir()),
                Ok(m) if m.file_type().is_symlink() => return Ok(false),
                Ok(_) => {}
            }
        }
        Ok(true)
    }

    fn existe_en_arbol(&self, ruta: &[u8]) -> Result<bool, GitError> {
        Ok(std::fs::symlink_metadata(self.raiz.join(bytes_a_ruta(ruta)?)).is_ok())
    }

    /// Repos anidados sin seguimiento y sin ningún commit: `add -A` falla con ellos.
    fn repos_anidados_sin_commits(&self) -> Result<Vec<PathBuf>, GitError> {
        let otros = git_bytes(
            &self.raiz,
            &args!["ls-files", "-z", "--others", "--exclude-standard"],
        )?;
        let mut lista = Vec::new();
        for campo in campos_nul(&otros) {
            let Some(sin_barra) = campo.strip_suffix(b"/") else {
                continue;
            };
            let ruta = bytes_a_ruta(sin_barra)?;
            let con_commits = git_bytes(
                &self.raiz.join(&ruta),
                &args!["rev-parse", "--verify", "--quiet", "HEAD"],
            )
            .is_ok();
            if !con_commits {
                lista.push(ruta);
            }
        }
        Ok(lista)
    }

    /// Árbol de trabajo actual contra `base` (incluye sin seguimiento, respeta `.gitignore`),
    /// con un índice y un directorio de objetos temporales: ni el índice ni los objetos del
    /// usuario se tocan.
    pub fn diff(&self, base: &str) -> Result<Vec<ArchivoDiff>, GitError> {
        validar_base(base)?;
        let mut indice = IndiceTemporal::nuevo()?;
        indice.aislar_objetos(&self.directorio_objetos()?)?;
        self.preparar_instantanea(&indice)?;
        let salida = indice.git(
            &self.raiz,
            &args![
                "-c",
                "core.quotePath=true",
                "-c",
                "diff.mnemonicPrefix=false",
                "-c",
                "diff.noprefix=false",
                "diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--submodule=short",
                "--cached",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "-M",
                base,
                "--"
            ],
        )?;
        Ok(parsear_diff(&salida))
    }
}

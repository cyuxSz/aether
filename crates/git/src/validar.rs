use crate::error::GitError;

fn invalido<T>(msg: impl Into<String>) -> Result<T, GitError> {
    Err(GitError::ArgumentoInvalido(msg.into()))
}

/// Valida un nombre de rama (o remoto) según las reglas de `git check-ref-format`, más
/// el rechazo de `-` inicial para que nunca se interprete como opción.
pub fn validar_rama(nombre: &str) -> Result<(), GitError> {
    let mal = |m: &str| invalido(format!("rama {nombre:?}: {m}"));
    if nombre.is_empty() {
        return mal("vacía");
    }
    // `+` inicial: git no lo rechaza como nombre, pero en un refspec (`+rama:rama`) forzaría
    // el push; se prohíbe por defensa en profundidad.
    if nombre.starts_with('-') || nombre.starts_with('+') {
        return mal("empieza con '-' o '+'");
    }
    if nombre == "@" {
        return mal("no puede ser '@'");
    }
    if nombre.starts_with('/') || nombre.ends_with('/') || nombre.contains("//") {
        return mal("barras mal ubicadas");
    }
    if nombre.contains("..") || nombre.contains("@{") {
        return mal("secuencia prohibida");
    }
    if nombre.ends_with('.') || nombre.ends_with(".lock") {
        return mal("terminación prohibida");
    }
    if nombre
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
    {
        return mal("carácter prohibido");
    }
    if nombre
        .split('/')
        .any(|p| p.starts_with('.') || p.ends_with(".lock"))
    {
        return mal("componente prohibido");
    }
    Ok(())
}

/// Valida el identificador de un hilo: 1–64 caracteres `[A-Za-z0-9._-]`, sin `-`/`.` inicial,
/// sin `..` y sin terminar en `.` ni en `.lock` (sin distinguir mayúsculas).
pub fn validar_hilo(hilo: &str) -> Result<(), GitError> {
    let mal = |m: &str| invalido(format!("hilo {hilo:?}: {m}"));
    if hilo.is_empty() || hilo.len() > 64 {
        return mal("longitud fuera de 1..=64");
    }
    if hilo.starts_with('-') || hilo.starts_with('.') || hilo.contains("..") {
        return mal("forma prohibida");
    }
    if hilo.ends_with('.') || hilo.to_ascii_lowercase().ends_with(".lock") {
        return mal("componente termina en '.' o en .lock");
    }
    if !hilo
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return mal("carácter no permitido");
    }
    Ok(())
}

/// Una referencia base (rama, etiqueta, sha, `HEAD~1`): no vacía, sin `-` inicial ni controles.
pub(crate) fn validar_base(base: &str) -> Result<(), GitError> {
    if base.is_empty() || base.starts_with('-') || base.chars().any(char::is_control) {
        return invalido(format!("base {base:?} no válida"));
    }
    Ok(())
}

/// Una ruta que no pueda confundirse con una opción.
pub(crate) fn validar_ruta(ruta: &std::path::Path) -> Result<(), GitError> {
    let s = ruta.to_string_lossy();
    if s.is_empty() || s.starts_with('-') {
        return invalido(format!("ruta {s:?} no válida"));
    }
    Ok(())
}

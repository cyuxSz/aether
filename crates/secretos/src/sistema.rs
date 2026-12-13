//! Almacén de secretos sobre el almacén de credenciales del sistema.

use std::sync::Mutex;

use keyring::{Entry, Error as ErrorKeyring};
use zeroize::{Zeroize, Zeroizing};

use crate::almacen::AlmacenSecretos;
use crate::clave::{Ambito, ClaveSecreto, MAX_SECRETOS_POR_AMBITO, NombreSecreto, SERVICIO};
use crate::secreto::{ErrorSecretos, Resultado, Secreto};

/// Serializa en el proceso las operaciones que leen y reescriben un índice.
static CERROJO_INDICE: Mutex<()> = Mutex::new(());

/// Sufijo del usuario de la entrada que guarda el índice de un ámbito. El
/// punto inicial no es válido en un nombre, así que no colisiona.
const SUFIJO_INDICE: &str = ".indice";

/// Almacén de credenciales del sistema operativo.
///
/// - Windows: Administrador de credenciales.
/// - macOS: Keychain.
/// - Linux/BSD: Secret Service por D-Bus (gnome-keyring, KWallet…). Si no
///   hay bus de sesión ni Secret Service (sin escritorio, por SSH, en un
///   contenedor), [`AlmacenSistema::abrir`] devuelve
///   [`ErrorSecretos::NoDisponible`]. No hay respaldo en texto plano: la
///   aplicación debe indicar que los secretos no están disponibles. Si la
///   colección está bloqueada, el sistema puede pedir al usuario que la
///   desbloquee con un diálogo propio.
///
/// Cada secreto es una entrada con servicio [`SERVICIO`] y usuario
/// [`ClaveSecreto::como_texto`] codificado. Como el almacén no ofrece una
/// búsqueda portable, cada ámbito guarda además un índice de nombres (nunca
/// valores) en la entrada `<ámbito>/.indice`, codificada igual.
///
/// Codificación del usuario: el Administrador de credenciales de Windows
/// compara los nombres de las entradas sin distinguir mayúsculas, mientras
/// que [`NombreSecreto`] e [`crate::IdProyecto`] sí las distinguen. Sin
/// codificar, `global/API_KEY` y `global/api_key` (o los índices de los
/// proyectos `App` y `app`) serían la misma entrada y uno pisaría o borraría
/// al otro. Por eso cada letra `A-Z` se escribe como `^` seguido de su
/// minúscula: `^` no es válido en nombres ni ids, así que la codificación
/// es reversible y dos claves distintas nunca coinciden aunque se comparen
/// sin distinguir mayúsculas. Se aplica en todos los sistemas para que las
/// entradas sean las mismas en cualquiera de ellos.
///
/// Escrituras: el valor se escribe antes que el índice y, si actualizar el
/// índice falla tras crear una entrada nueva, la entrada se borra. Al borrar
/// se lee el índice antes de tocar la entrada. Un índice con líneas
/// inválidas se trata como error y nunca se reescribe.
///
/// Límites portables: valores de hasta [`crate::MAX_BYTES_VALOR`] bytes,
/// nombres de hasta [`crate::MAX_LARGO_NOMBRE`] caracteres y
/// [`MAX_SECRETOS_POR_AMBITO`] secretos por ámbito.
#[derive(Debug)]
pub struct AlmacenSistema {
    _privado: (),
}

impl AlmacenSistema {
    /// Comprueba que el almacén del sistema está disponible.
    pub fn abrir() -> Resultado<Self> {
        match Entry::store_status() {
            Ok(()) => Ok(Self { _privado: () }),
            Err(e) => Err(ErrorSecretos::NoDisponible(describir(e).to_owned())),
        }
    }

    fn entrada(usuario: &str) -> Resultado<Entry> {
        Entry::new(SERVICIO, &codificar_usuario(usuario)).map_err(convertir)
    }

    fn usuario_indice(ambito: &Ambito) -> String {
        format!("{}/{SUFIJO_INDICE}", ambito.prefijo())
    }

    fn leer_indice(ambito: &Ambito) -> Resultado<Vec<NombreSecreto>> {
        let ilegible = || ErrorSecretos::Almacen("índice de secretos ilegible".to_owned());
        let entrada = Self::entrada(&Self::usuario_indice(ambito))?;
        let bytes = match entrada.get_secret() {
            Ok(b) => b,
            Err(ErrorKeyring::NoEntry) => return Ok(Vec::new()),
            Err(e) => return Err(convertir(e)),
        };
        let texto = String::from_utf8(bytes).map_err(|_| ilegible())?;
        if texto.is_empty() {
            return Ok(Vec::new());
        }
        let mut nombres = texto
            .split('\n')
            .map(|n| NombreSecreto::new(n).map_err(|_| ilegible()))
            .collect::<Resultado<Vec<_>>>()?;
        nombres.sort();
        nombres.dedup();
        Ok(nombres)
    }

    fn escribir_indice(ambito: &Ambito, nombres: &[NombreSecreto]) -> Resultado<()> {
        let entrada = Self::entrada(&Self::usuario_indice(ambito))?;
        if nombres.is_empty() {
            return match entrada.delete_credential() {
                Ok(()) | Err(ErrorKeyring::NoEntry) => Ok(()),
                Err(e) => Err(convertir(e)),
            };
        }
        let texto = nombres
            .iter()
            .map(NombreSecreto::como_str)
            .collect::<Vec<_>>()
            .join("\n");
        entrada.set_secret(texto.as_bytes()).map_err(convertir)
    }

    /// `true` si la entrada del secreto existe en el almacén (sin mirar el
    /// índice).
    fn existe_entrada(clave: &ClaveSecreto) -> Resultado<bool> {
        match Self::entrada(&clave.como_texto())?.get_secret() {
            Ok(bytes) => {
                drop(Zeroizing::new(bytes));
                Ok(true)
            }
            Err(ErrorKeyring::NoEntry) => Ok(false),
            Err(e) => Err(convertir(e)),
        }
    }

    /// Escribe el valor y actualiza el índice. Con `solo_si_nuevo`, falla
    /// con `YaExiste` si la entrada ya existe. Debe llamarse con
    /// [`CERROJO_INDICE`] tomado.
    fn escribir(clave: &ClaveSecreto, valor: &Secreto, solo_si_nuevo: bool) -> Resultado<()> {
        let mut nombres = Self::leer_indice(clave.ambito())?;
        let nuevo_en_indice = !nombres.contains(clave.nombre());
        // Solo se consulta la entrada cuando hace falta: para no sobrescribir
        // o para saber si se puede borrar al revertir.
        let existia = if solo_si_nuevo || nuevo_en_indice {
            Self::existe_entrada(clave)?
        } else {
            true
        };
        if solo_si_nuevo && existia {
            return Err(ErrorSecretos::YaExiste(clave.como_texto()));
        }
        if nuevo_en_indice && nombres.len() >= MAX_SECRETOS_POR_AMBITO {
            return Err(ErrorSecretos::AmbitoLleno);
        }
        let entrada = Self::entrada(&clave.como_texto())?;
        entrada
            .set_secret(valor.exponer().as_bytes())
            .map_err(convertir)?;
        if nuevo_en_indice {
            nombres.push(clave.nombre().clone());
            nombres.sort();
            if let Err(e) = Self::escribir_indice(clave.ambito(), &nombres) {
                // Sin índice la entrada quedaría oculta a `listar`: se revierte
                // si la creó esta llamada. El fallo al revertir se ignora para
                // devolver el error original.
                if !existia {
                    let _ = entrada.delete_credential();
                }
                return Err(e);
            }
        }
        Ok(())
    }
}

/// Codifica el usuario de una entrada de forma reversible y sensible a
/// mayúsculas aunque el almacén compare sin distinguirlas: cada `A-Z` pasa
/// a `^` seguido de su minúscula. Ver [`AlmacenSistema`].
fn codificar_usuario(usuario: &str) -> String {
    let mut codificado = String::with_capacity(usuario.len() * 2);
    for c in usuario.chars() {
        if c.is_ascii_uppercase() {
            codificado.push('^');
            codificado.push(c.to_ascii_lowercase());
        } else {
            codificado.push(c);
        }
    }
    codificado
}

impl AlmacenSecretos for AlmacenSistema {
    fn guardar(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()> {
        let _cerrojo = CERROJO_INDICE.lock().unwrap_or_else(|e| e.into_inner());
        Self::escribir(clave, valor, false)
    }

    fn crear(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()> {
        let _cerrojo = CERROJO_INDICE.lock().unwrap_or_else(|e| e.into_inner());
        Self::escribir(clave, valor, true)
    }

    fn leer_valor(&self, clave: &ClaveSecreto) -> Resultado<Secreto> {
        match Self::entrada(&clave.como_texto())?.get_secret() {
            Ok(bytes) => Secreto::desde_bytes(bytes),
            Err(ErrorKeyring::NoEntry) => Err(ErrorSecretos::NoEncontrado(clave.como_texto())),
            Err(e) => Err(convertir(e)),
        }
    }

    fn borrar(&self, clave: &ClaveSecreto) -> Resultado<bool> {
        let _cerrojo = CERROJO_INDICE.lock().unwrap_or_else(|e| e.into_inner());
        // Se lee el índice primero: si no se puede leer, no se borra nada.
        let mut nombres = Self::leer_indice(clave.ambito())?;
        let habia = match Self::entrada(&clave.como_texto())?.delete_credential() {
            Ok(()) => true,
            Err(ErrorKeyring::NoEntry) => false,
            Err(e) => return Err(convertir(e)),
        };
        let antes = nombres.len();
        nombres.retain(|n| n != clave.nombre());
        if nombres.len() != antes {
            Self::escribir_indice(clave.ambito(), &nombres)?;
        }
        Ok(habia)
    }

    fn listar(&self, ambito: &Ambito) -> Resultado<Vec<NombreSecreto>> {
        Self::leer_indice(ambito)
    }

    fn existe(&self, clave: &ClaveSecreto) -> Resultado<bool> {
        Self::existe_entrada(clave)
    }
}

/// Convierte un error del almacén sin formatear su contenido: algunas
/// variantes llevan el blob guardado, que se borra antes de soltarlo.
fn convertir(e: ErrorKeyring) -> ErrorSecretos {
    let texto = describir(&e);
    match e {
        ErrorKeyring::BadEncoding(mut blob) | ErrorKeyring::BadDataFormat(mut blob, _) => {
            blob.zeroize();
            ErrorSecretos::Almacen(texto.to_owned())
        }
        ErrorKeyring::NoDefaultStore => ErrorSecretos::NoDisponible(texto.to_owned()),
        _ => ErrorSecretos::Almacen(texto.to_owned()),
    }
}

/// Texto fijo por variante; nunca incluye los datos que acompañan al error.
fn describir(e: &ErrorKeyring) -> &'static str {
    match e {
        ErrorKeyring::PlatformFailure(_) => "fallo del almacén del sistema",
        ErrorKeyring::NoStorageAccess(_) => "sin acceso al almacén del sistema (¿bloqueado?)",
        ErrorKeyring::NoEntry => "entrada inexistente",
        ErrorKeyring::BadEncoding(_) => "la entrada no es UTF-8",
        ErrorKeyring::BadDataFormat(..) => "formato de entrada inesperado",
        ErrorKeyring::BadStoreFormat(_) => "formato del almacén inesperado",
        ErrorKeyring::TooLong(..) => "un atributo supera el límite del almacén",
        ErrorKeyring::Invalid(..) => "parámetro rechazado por el almacén",
        ErrorKeyring::Ambiguous(_) => "varias entradas coinciden con la clave",
        ErrorKeyring::NoDefaultStore => "no hay almacén de credenciales del sistema",
        ErrorKeyring::NotSupportedByStore(_) => "operación no admitida por el almacén",
        _ => "error desconocido del almacén",
    }
}

#[cfg(test)]
mod tests {
    use super::codificar_usuario;

    #[test]
    fn el_usuario_codificado_distingue_mayusculas_aunque_se_compare_sin_ellas() {
        assert_eq!(codificar_usuario("global/api_key"), "global/api_key");
        assert_eq!(codificar_usuario("global/API_KEY"), "global/^a^p^i_^k^e^y");
        assert_ne!(
            codificar_usuario("global/API_KEY"),
            codificar_usuario("global/api_key")
        );

        let usuarios = [
            "global/API_KEY",
            "global/api_key",
            "global/Api_Key",
            "global/aPI_KEY",
            "proyecto:App/TOKEN",
            "proyecto:app/TOKEN",
            "proyecto:App/.indice",
            "proyecto:app/.indice",
            "dispositivo/Telefono",
            "dispositivo/telefono",
        ];
        for a in usuarios {
            for b in usuarios {
                let (ca, cb) = (codificar_usuario(a), codificar_usuario(b));
                assert_eq!(
                    ca.eq_ignore_ascii_case(&cb),
                    a == b,
                    "{a} y {b} deben coincidir sin distinguir mayúsculas solo si son idénticos"
                );
            }
        }
    }

    #[test]
    fn el_usuario_codificado_no_tiene_mayusculas_y_cabe_en_el_almacen() {
        let largo = format!("proyecto:{}/{}", "A".repeat(64), "B".repeat(64));
        let codificado = codificar_usuario(&largo);
        assert!(!codificado.bytes().any(|c| c.is_ascii_uppercase()));
        // Límite de usuario del Administrador de credenciales de Windows.
        assert!(codificado.len() <= 513);
    }
}

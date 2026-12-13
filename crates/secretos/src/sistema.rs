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
/// [`ClaveSecreto::como_texto`]. Como el almacén no ofrece una búsqueda
/// portable, cada ámbito guarda además un índice de nombres (nunca valores)
/// en la entrada `<ámbito>/.indice`.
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
        Entry::new(SERVICIO, usuario).map_err(convertir)
    }

    fn usuario_indice(ambito: &Ambito) -> String {
        format!("{}/{SUFIJO_INDICE}", ambito.prefijo())
    }

    fn leer_indice(ambito: &Ambito) -> Resultado<Vec<NombreSecreto>> {
        let entrada = Self::entrada(&Self::usuario_indice(ambito))?;
        let bytes = match entrada.get_secret() {
            Ok(b) => b,
            Err(ErrorKeyring::NoEntry) => return Ok(Vec::new()),
            Err(e) => return Err(convertir(e)),
        };
        let texto = String::from_utf8(bytes)
            .map_err(|_| ErrorSecretos::Almacen("índice de secretos ilegible".to_owned()))?;
        let mut nombres: Vec<NombreSecreto> = texto
            .split('\n')
            .filter_map(|n| NombreSecreto::new(n).ok())
            .collect();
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
}

impl AlmacenSecretos for AlmacenSistema {
    fn guardar(&self, clave: &ClaveSecreto, valor: &Secreto) -> Resultado<()> {
        let _cerrojo = CERROJO_INDICE.lock().unwrap_or_else(|e| e.into_inner());
        let mut nombres = Self::leer_indice(clave.ambito())?;
        let nuevo = !nombres.contains(clave.nombre());
        if nuevo && nombres.len() >= MAX_SECRETOS_POR_AMBITO {
            return Err(ErrorSecretos::AmbitoLleno);
        }
        Self::entrada(&clave.como_texto())?
            .set_secret(valor.exponer().as_bytes())
            .map_err(convertir)?;
        if nuevo {
            nombres.push(clave.nombre().clone());
            nombres.sort();
            Self::escribir_indice(clave.ambito(), &nombres)?;
        }
        Ok(())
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
        let habia = match Self::entrada(&clave.como_texto())?.delete_credential() {
            Ok(()) => true,
            Err(ErrorKeyring::NoEntry) => false,
            Err(e) => return Err(convertir(e)),
        };
        let mut nombres = Self::leer_indice(clave.ambito())?;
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
        match Self::entrada(&clave.como_texto())?.get_secret() {
            Ok(bytes) => {
                drop(Zeroizing::new(bytes));
                Ok(true)
            }
            Err(ErrorKeyring::NoEntry) => Ok(false),
            Err(e) => Err(convertir(e)),
        }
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

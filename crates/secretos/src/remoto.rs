//! Superficie que se ofrece al control remoto: metadatos, escrituras que
//! requieren confirmación en el escritorio y tokens de dispositivos.
//!
//! El servidor remoto solo debe recibir [`VistaRemota`] y
//! [`TokensDispositivo`], nunca el [`AlmacenSecretos`] directamente.

use std::fmt;

use serde::Serialize;

use crate::almacen::AlmacenSecretos;
use crate::clave::{Ambito, ClaveSecreto, MAX_BYTES_VALOR, NombreSecreto};
use crate::secreto::{ErrorSecretos, Resultado, Secreto};

/// Longitud mínima de un token de dispositivo, en bytes.
pub const MIN_BYTES_TOKEN: usize = 32;

const PROHIBIDO_DISPOSITIVOS: &str = "el ámbito de dispositivos no es accesible en remoto";

/// Lo único que el remoto ve de un secreto: su clave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetadatoSecreto {
    pub clave: ClaveSecreto,
}

/// Vista de solo metadatos del almacén. Nunca expone valores.
pub struct VistaRemota<'a> {
    almacen: &'a dyn AlmacenSecretos,
}

impl<'a> VistaRemota<'a> {
    pub fn new(almacen: &'a dyn AlmacenSecretos) -> Self {
        Self { almacen }
    }

    /// Claves de los secretos del ámbito. `Prohibido` para dispositivos.
    pub fn listar(&self, ambito: &Ambito) -> Resultado<Vec<MetadatoSecreto>> {
        if matches!(ambito, Ambito::Dispositivos) {
            return Err(ErrorSecretos::Prohibido(PROHIBIDO_DISPOSITIVOS));
        }
        Ok(self
            .almacen
            .listar(ambito)?
            .into_iter()
            .map(|nombre| MetadatoSecreto {
                clave: ClaveSecreto::new(ambito.clone(), nombre),
            })
            .collect())
    }

    /// Prepara la creación de un secreto nuevo. No escribe nada: la
    /// solicitud solo se aplica con [`SolicitudEscritura::confirmar`].
    /// Nunca sobrescribe (`YaExiste`) ni toca dispositivos (`Prohibido`).
    pub fn solicitar_escritura(
        &self,
        clave: ClaveSecreto,
        valor: Secreto,
    ) -> Resultado<SolicitudEscritura> {
        if matches!(clave.ambito(), Ambito::Dispositivos) {
            return Err(ErrorSecretos::Prohibido(PROHIBIDO_DISPOSITIVOS));
        }
        if self.almacen.existe(&clave)? {
            return Err(ErrorSecretos::YaExiste(clave.como_texto()));
        }
        Ok(SolicitudEscritura { clave, valor })
    }
}

impl fmt::Debug for VistaRemota<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VistaRemota")
    }
}

/// Escritura remota pendiente de confirmar en el escritorio. Soltarla la
/// rechaza y borra el valor de memoria.
#[derive(Debug)]
pub struct SolicitudEscritura {
    clave: ClaveSecreto,
    valor: Secreto,
}

impl SolicitudEscritura {
    pub fn clave(&self) -> &ClaveSecreto {
        &self.clave
    }

    /// Aplica la solicitud. Crea el secreto solo si sigue sin existir, de
    /// forma atómica, para no pisar un secreto creado entre la solicitud y
    /// la confirmación.
    pub fn confirmar(
        self,
        almacen: &dyn AlmacenSecretos,
        _confirmacion: ConfirmacionLocal,
    ) -> Resultado<()> {
        if matches!(self.clave.ambito(), Ambito::Dispositivos) {
            return Err(ErrorSecretos::Prohibido(PROHIBIDO_DISPOSITIVOS));
        }
        almacen.crear(&self.clave, &self.valor)
    }
}

/// Prueba de que el usuario confirmó en la interfaz del escritorio. Solo se
/// crea con [`ConfirmacionLocal::del_escritorio`]; no se deserializa.
#[derive(Debug)]
pub struct ConfirmacionLocal {
    _privado: (),
}

impl ConfirmacionLocal {
    /// Solo debe llamarse desde la interfaz local, tras la acción explícita
    /// del usuario.
    pub fn del_escritorio() -> Self {
        Self { _privado: () }
    }
}

/// Tokens de los dispositivos emparejados, guardados en
/// [`Ambito::Dispositivos`].
pub struct TokensDispositivo<'a> {
    almacen: &'a dyn AlmacenSecretos,
}

impl<'a> TokensDispositivo<'a> {
    pub fn new(almacen: &'a dyn AlmacenSecretos) -> Self {
        Self { almacen }
    }

    fn clave(id: &NombreSecreto) -> ClaveSecreto {
        ClaveSecreto::new(Ambito::Dispositivos, id.clone())
    }

    /// Registra (o reemplaza) el token de un dispositivo. Al menos
    /// [`MIN_BYTES_TOKEN`] bytes.
    pub fn registrar(&self, id: &NombreSecreto, token: &Secreto) -> Resultado<()> {
        if token.exponer().len() < MIN_BYTES_TOKEN {
            return Err(ErrorSecretos::ValorInvalido(
                "el token de dispositivo es demasiado corto",
            ));
        }
        self.almacen.guardar(&Self::clave(id), token)
    }

    /// Devuelve el dispositivo cuyo token coincide. Compara en tiempo
    /// constante y recorre todos los dispositivos sin cortar al primer
    /// acierto.
    ///
    /// Un candidato con menos de [`MIN_BYTES_TOKEN`] o más de
    /// [`MAX_BYTES_VALOR`] bytes se rechaza sin consultar el almacén. Los
    /// tokens guardados con menos de [`MIN_BYTES_TOKEN`] bytes (escritos por
    /// otra vía que no sea [`TokensDispositivo::registrar`]) nunca verifican.
    pub fn verificar(&self, candidato: &str) -> Resultado<Option<NombreSecreto>> {
        if !(MIN_BYTES_TOKEN..=MAX_BYTES_VALOR).contains(&candidato.len()) {
            return Ok(None);
        }
        let mut encontrado = None;
        for id in self.almacen.listar(&Ambito::Dispositivos)? {
            let guardado = match self.almacen.leer_valor(&Self::clave(&id)) {
                Ok(v) => v,
                Err(ErrorSecretos::NoEncontrado(_)) => continue,
                Err(e) => return Err(e),
            };
            let bytes = guardado.exponer().as_bytes();
            // Sin cortocircuito: la comparación se hace siempre.
            let coincide = iguales_tiempo_constante(bytes, candidato.as_bytes())
                & (bytes.len() >= MIN_BYTES_TOKEN);
            if coincide && encontrado.is_none() {
                encontrado = Some(id);
            }
        }
        Ok(encontrado)
    }

    /// Revoca el token. `false` si el dispositivo no estaba registrado.
    pub fn revocar(&self, id: &NombreSecreto) -> Resultado<bool> {
        self.almacen.borrar(&Self::clave(id))
    }

    /// Dispositivos registrados, ordenados.
    pub fn dispositivos(&self) -> Resultado<Vec<NombreSecreto>> {
        self.almacen.listar(&Ambito::Dispositivos)
    }
}

impl fmt::Debug for TokensDispositivo<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokensDispositivo")
    }
}

/// Comparación sin salidas tempranas dependientes del contenido. Solo la
/// longitud puede filtrarse.
fn iguales_tiempo_constante(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diferencia = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diferencia) == 0
}

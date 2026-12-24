//! Optional at runtime. Only short-lived account processes load libsecret.
//! Fail closed if the service falls back to an unencrypted D-Bus session.
use super::{Result, Store};
use crate::Error::Keyring;
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::null_mut as null;
use zeroize::Zeroizing;

type Ptr = *mut c_void;
type Str = *const c_char;

pub struct Service {
    lib: &'static Library,
    service: Ptr,
    /// The program name on every entry, so each secret has its own place.
    app: &'static CStr,
    /// What a keyring manager shows.
    label: &'static CStr,
}

// All functions below use the libsecret-1 and GLib C ABIs. GIO keeps worker
// threads and registered types alive even after the last reference is gone.
macro_rules! symbol {
    ($lib:expr, $name:ident, ($($arg:ty),*) -> $out:ty) => {
        $lib.get::<unsafe extern "C" fn($($arg),*) -> $out>(
            concat!(stringify!($name), "\0").as_bytes()
        ).map_err(|_| Keyring)?
    }
}

impl Service {
    pub fn open(app: &'static CStr, label: &'static CStr) -> Result<Self> {
        // SAFETY: the library stays loaded until this single-command process exits.
        // Pointers returned by GLib are checked before use. No unlock prompts.
        unsafe {
            let lib = Box::leak(Box::new(
                Library::new("libsecret-1.so.0").map_err(|_| Keyring)?,
            ));
            let get = symbol!(lib, secret_service_get_sync, (c_int,Ptr,Ptr) -> Ptr);
            let algorithm = symbol!(lib, secret_service_get_session_algorithms, (Ptr) -> Str);
            let collection =
                symbol!(lib, secret_collection_for_alias_sync, (Ptr,Str,c_int,Ptr,Ptr) -> Ptr);
            let locked = symbol!(lib, secret_collection_get_locked, (Ptr) -> c_int);
            let unref = symbol!(lib, g_object_unref, (Ptr) -> ());
            let service = get(2, null(), null()); // SECRET_SERVICE_OPEN_SESSION
            if service.is_null() {
                return Err(Keyring);
            }
            let alg = algorithm(service);
            if alg.is_null() || CStr::from_ptr(alg) != c"dh-ietf1024-sha256-aes128-cbc-pkcs7" {
                return Err(Keyring);
            }
            let default = collection(service, c"default".as_ptr(), 0, null(), null());
            if default.is_null() {
                return Err(Keyring);
            }
            let unavailable = locked(default) != 0;
            unref(default);
            if unavailable {
                return Err(Keyring);
            }
            Ok(Self {
                lib,
                service,
                app,
                label,
            })
        }
    }

    fn attrs<T>(&self, id: &str, action: impl FnOnce(Ptr) -> Result<T>) -> Result<T> {
        let id = CString::new(id).map_err(|_| Keyring)?;
        // SAFETY: both key and value pointers outlive this synchronous call.
        // The hash table has no key or value destructors.
        unsafe {
            let hash = symbol!(self.lib, g_str_hash, (Ptr) -> u32);
            let equal = symbol!(self.lib, g_str_equal, (Ptr,Ptr) -> c_int);
            let new = symbol!(self.lib, g_hash_table_new, (unsafe extern "C" fn(Ptr)->u32,unsafe extern "C" fn(Ptr,Ptr)->c_int) -> Ptr);
            let insert = symbol!(self.lib, g_hash_table_insert, (Ptr,Str,Str) -> c_int);
            let unref = symbol!(self.lib, g_hash_table_unref, (Ptr) -> ());
            let attrs = new(*hash, *equal);
            insert(attrs, c"application".as_ptr(), self.app.as_ptr());
            insert(attrs, c"profile".as_ptr(), id.as_ptr());
            let result = action(attrs);
            unref(attrs);
            result
        }
    }
}

impl Store for Service {
    fn load(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        // SAFETY: only copy the reported bytes while SecretValue is owned.
        self.attrs(id, |attrs| unsafe {
            let lookup =
                symbol!(self.lib, secret_service_lookup_sync, (Ptr,Ptr,Ptr,Ptr,*mut Ptr) -> Ptr);
            let get = symbol!(self.lib, secret_value_get, (Ptr,*mut usize) -> Str);
            let release = symbol!(self.lib, secret_value_unref, (Ptr) -> ());
            let free = symbol!(self.lib, g_error_free, (Ptr) -> ());
            let mut error = null();
            let value = lookup(self.service, null(), attrs, null(), &mut error);
            if !error.is_null() {
                free(error);
                return Err(Keyring);
            }
            if value.is_null() {
                return Ok(None);
            }
            let mut len = 0;
            let bytes = get(value, &mut len);
            let result = if bytes.is_null() || len > 512 * 1024 {
                Err(Keyring)
            } else {
                Ok(Some(Zeroizing::new(
                    std::slice::from_raw_parts(bytes.cast(), len).to_vec(),
                )))
            };
            release(value);
            result
        })
    }

    fn save(&self, id: &str, data: &[u8]) -> Result<()> {
        // SAFETY: secret_value_new copies data. One store replaces the entire
        // credential record with matching attributes in the default collection.
        self.attrs(id, |attrs| unsafe {
            let new = symbol!(self.lib, secret_value_new, (Str,isize,Str) -> Ptr);
            let store = symbol!(self.lib, secret_service_store_sync, (Ptr,Ptr,Ptr,Str,Str,Ptr,Ptr,Ptr) -> c_int);
            let release = symbol!(self.lib, secret_value_unref, (Ptr) -> ());
            let value = new(data.as_ptr().cast(), data.len() as isize, c"application/json".as_ptr());
            if value.is_null() { return Err(Keyring); }
            let ok = store(self.service, null(), attrs, null(), self.label.as_ptr(), value, null(), null());
            release(value);
            (ok != 0).then_some(()).ok_or(Keyring)
        })
    }

    fn clear(&self, id: &str) -> Result<()> {
        // SAFETY: attrs is scoped to the selected profile and this application.
        self.attrs(id, |attrs| unsafe {
            let clear =
                symbol!(self.lib, secret_service_clear_sync, (Ptr,Ptr,Ptr,Ptr,Ptr) -> c_int);
            (clear(self.service, null(), attrs, null(), null()) != 0)
                .then_some(())
                .ok_or(Keyring)
        })
    }
}

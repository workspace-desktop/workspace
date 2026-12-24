//! Linux-PAM expects a C conversation function. Only answer a single
//! hidden password prompt. Never send the password to a visible prompt.
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    path::Path,
    ptr,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub type Password = Zeroizing<String>;
pub const LIMIT: usize = 511;

pub fn empty() -> Password {
    Zeroizing::new(String::with_capacity(LIMIT))
}

pub struct User {
    name: CString,
    pub display: String,
}

impl User {
    pub fn current() -> Option<Self> {
        let mut buf = [0u8; 16384];
        let mut pwd = std::mem::MaybeUninit::uninit();
        let mut found = ptr::null_mut();
        // SAFETY: all pointers are valid through the copies below. Use the
        // real uid, independent of USER, LOGNAME or the graphical session.
        unsafe {
            if libc::getpwuid_r(
                libc::getuid(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            ) != 0
                || found.is_null()
                || (*found).pw_name.is_null()
            {
                return None;
            }
            let name = CStr::from_ptr((*found).pw_name).to_owned();
            let display = if (*found).pw_gecos.is_null() {
                String::new()
            } else {
                CStr::from_ptr((*found).pw_gecos)
                    .to_string_lossy()
                    .split(',')
                    .next()?
                    .trim()
                    .to_owned()
            };
            let display = if display.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                display
            };
            Some(Self { name, display })
        }
    }

    pub fn login(&self) -> &str {
        self.name.to_str().unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Accepted,
    Rejected,
    Unavailable,
}

pub trait Authenticator {
    fn check(&self, user: &CStr, password: &str) -> Outcome;
}

pub struct Pam;

pub fn verify(auth: &impl Authenticator, user: &User, password: Password) -> Outcome {
    if password.is_empty() || password.len() > LIMIT || password.contains('\0') {
        return Outcome::Rejected;
    }
    auth.check(&user.name, &password)
}

#[derive(Default)]
pub struct Attempts {
    pending: bool,
    retry: Option<Instant>,
    failures: u32,
    pub unavailable: bool,
}

impl Attempts {
    pub fn begin(&mut self, now: Instant) -> bool {
        if self.pending || self.retry.is_some_and(|t| t > now) {
            return false;
        }
        self.pending = true;
        true
    }
    pub fn finish(&mut self, outcome: Outcome, now: Instant) -> bool {
        if !self.pending {
            return false;
        }
        self.pending = false;
        self.unavailable = outcome == Outcome::Unavailable;
        let ok = outcome == Outcome::Accepted;
        if !ok {
            self.failures = (self.failures + 1).min(5);
            self.retry = Some(now + Duration::from_secs(1 << (self.failures - 1)));
        }
        ok
    }
    pub fn pending(&self) -> bool {
        self.pending
    }
    pub fn delay(&self, now: Instant) -> Option<Duration> {
        self.retry
            .and_then(|t| t.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }
    pub fn failed(&self) -> bool {
        self.failures > 0
    }
}

#[repr(C)]
struct Message {
    style: c_int,
    text: *const c_char,
}
#[repr(C)]
struct Response {
    text: *mut c_char,
    code: c_int,
}
#[repr(C)]
struct Conversation {
    callback:
        unsafe extern "C" fn(c_int, *mut *const Message, *mut *mut Response, *mut c_void) -> c_int,
    data: *mut c_void,
}

#[link(name = "libpam.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn pam_start(
        service: *const c_char,
        name: *const c_char,
        conv: *const Conversation,
        handle: *mut *mut c_void,
    ) -> c_int;
    fn pam_authenticate(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_acct_mgmt(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_get_item(handle: *mut c_void, item: c_int, value: *mut *const c_void) -> c_int;
    fn pam_end(handle: *mut c_void, status: c_int) -> c_int;
}

const PAM_AUTH_ERR: c_int = 7;
const PAM_MAXTRIES: c_int = 11;
const PAM_CONV_ERR: c_int = 19;
const PAM_USER: c_int = 2;
const DISALLOW_NULL: c_int = 1;

struct Prompt<'a> {
    secret: Option<&'a str>,
    failed: bool,
}

unsafe extern "C" fn converse(
    count: c_int,
    msgs: *mut *const Message,
    out: *mut *mut Response,
    data: *mut c_void,
) -> c_int {
    let Some(state) = data.cast::<Prompt<'_>>().as_mut() else {
        return PAM_CONV_ERR;
    };
    // A module may turn a conversation failure into PAM_AUTH_ERR.
    // Remember it even if a later module accepts the credentials.
    let failed = std::mem::replace(&mut state.failed, true);
    if failed || !(1..=32).contains(&count) || msgs.is_null() || out.is_null() {
        return PAM_CONV_ERR;
    }
    // SAFETY: Linux-PAM supplies count message pointers and writable out.
    // The conversation data lives until pam_end returns on this thread.
    let secret = &mut state.secret;
    let mut prompt = None;
    for i in 0..count as usize {
        let Some(msg) = (*msgs.add(i)).as_ref() else {
            return PAM_CONV_ERR;
        };
        match msg.style {
            1 if prompt.is_none() && secret.is_some() => prompt = Some(i),
            3 | 4 => (), // Error or informational text.
            _ => return PAM_CONV_ERR,
        }
    }
    // PAM owns and frees the responses on success. Zeroed allocation
    // terminates the password and supplies empty informational responses.
    let replies = libc::calloc(count as usize, std::mem::size_of::<Response>()).cast::<Response>();
    if replies.is_null() {
        return PAM_CONV_ERR;
    }
    if let Some(i) = prompt {
        let bytes = secret.take().unwrap_or_default().as_bytes();
        let text = libc::calloc(bytes.len() + 1, 1).cast::<u8>();
        if text.is_null() {
            libc::free(replies.cast());
            return PAM_CONV_ERR;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), text, bytes.len());
        (*replies.add(i)).text = text.cast();
    }
    state.failed = false;
    *out = replies;
    0
}

/// Where Linux-PAM looks for a service. openSUSE keeps `login` and `vlock` in /usr.
const PAM_DIRS: [&str; 3] = ["/etc/pam.d", "/usr/lib/pam.d", "/usr/etc/pam.d"];

/// The first service one of `dirs` has. PAM would use its `other` rules, which refuse
/// every password, for a service that does not exist.
fn service(dirs: &[&str]) -> Option<&'static CStr> {
    [c"workspace-lock", c"vlock", c"system-local-login", c"login"]
        .into_iter()
        .find(|s| {
            let name = s.to_string_lossy();
            dirs.iter()
                .any(|dir| Path::new(dir).join(name.as_ref()).is_file())
        })
}

impl Authenticator for Pam {
    fn check(&self, user: &CStr, password: &str) -> Outcome {
        let Some(service) = service(&PAM_DIRS) else {
            return Outcome::Unavailable;
        };
        authenticate(user, password, |conv, handle| {
            // SAFETY: authenticate keeps the conversation and name alive
            // until pam_end returns.
            unsafe { pam_start(service.as_ptr(), user.as_ptr(), conv, handle) }
        })
    }
}

fn authenticate(
    user: &CStr,
    password: &str,
    start: impl FnOnce(&Conversation, &mut *mut c_void) -> c_int,
) -> Outcome {
    let mut secret = Prompt {
        secret: Some(password),
        failed: false,
    };
    let conv = Conversation {
        callback: converse,
        data: ptr::from_mut(&mut secret).cast(),
    };
    let mut handle = ptr::null_mut();
    // SAFETY: the C strings and conversation outlive the PAM handle.
    // On success pam_get_item returns a string owned by that handle.
    unsafe {
        if start(&conv, &mut handle) != 0 || handle.is_null() {
            return Outcome::Unavailable;
        }
        let auth = pam_authenticate(handle, DISALLOW_NULL);
        let mut status = auth;
        if status == 0 {
            status = pam_acct_mgmt(handle, 0);
        }
        let mut name = ptr::null();
        let ok = status == 0
            && pam_get_item(handle, PAM_USER, &mut name) == 0
            && !name.is_null()
            && CStr::from_ptr(name.cast()) == user;
        if pam_end(handle, status) != 0 || secret.failed {
            Outcome::Unavailable
        } else if ok {
            Outcome::Accepted
        } else if matches!(auth, PAM_AUTH_ERR | PAM_MAXTRIES) {
            Outcome::Rejected
        } else {
            Outcome::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_linux_pam_policies_check_auth_and_account() {
        extern "C" {
            fn pam_start_confdir(
                service: *const c_char,
                name: *const c_char,
                conv: *const Conversation,
                dir: *const c_char,
                handle: *mut *mut c_void,
            ) -> c_int;
        }
        let dir = std::env::temp_dir().join(format!("workspace-pam-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let service = dir.join("fixture");
        for (auth, acct, expected) in [
            ("deny", "permit", Outcome::Rejected),
            ("permit", "deny", Outcome::Unavailable),
            ("permit", "permit", Outcome::Accepted),
        ] {
            std::fs::write(
                &service,
                format!("auth required pam_{auth}.so\naccount required pam_{acct}.so\n"),
            )
            .unwrap();
            let user = c"workspace-test";
            let ok = authenticate(user, "fixture", |conv, handle| unsafe {
                pam_start_confdir(
                    c"fixture".as_ptr(),
                    user.as_ptr(),
                    conv,
                    path.as_ptr(),
                    handle,
                )
            });
            assert_eq!(ok, expected);
        }
        std::fs::remove_file(service).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn a_service_is_found_in_every_folder_pam_reads() {
        let dir = std::env::temp_dir().join(format!("workspace-pam-dirs-{}", std::process::id()));
        let (etc, usr) = (dir.join("etc"), dir.join("usr"));
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::create_dir_all(&usr).unwrap();
        let dirs = [etc.to_str().unwrap(), usr.to_str().unwrap()];
        assert_eq!(service(&dirs), None);
        std::fs::write(usr.join("login"), "").unwrap();
        assert_eq!(service(&dirs), Some(c"login"));
        std::fs::write(etc.join("vlock"), "").unwrap();
        assert_eq!(service(&dirs), Some(c"vlock"));
        std::fs::remove_dir_all(dir).unwrap();
        assert!(PAM_DIRS.contains(&"/usr/lib/pam.d"));
    }
    struct Fake;
    impl Authenticator for Fake {
        fn check(&self, user: &CStr, password: &str) -> Outcome {
            if user == c"test" && password == "correct" {
                Outcome::Accepted
            } else {
                Outcome::Rejected
            }
        }
    }
    #[test]
    fn fake_authentication_and_throttle() {
        let user = User {
            name: c"test".into(),
            display: "Test".into(),
        };
        let mut attempts = Attempts::default();
        let now = Instant::now();
        assert!(attempts.begin(now));
        assert!(!attempts.begin(now));
        assert!(!attempts.finish(verify(&Fake, &user, Zeroizing::new("wrong".into())), now));
        assert!(!attempts.begin(now));
        assert!(attempts.begin(now + Duration::from_secs(1)));
        assert!(attempts.finish(verify(&Fake, &user, Zeroizing::new("correct".into())), now));
        assert!(!attempts.finish(Outcome::Accepted, now));
        assert_eq!(verify(&Fake, &user, empty()), Outcome::Rejected);
        assert!(attempts.begin(now + Duration::from_secs(2)));
        assert!(!attempts.finish(Outcome::Unavailable, now));
        assert!(attempts.unavailable);
        assert_eq!(
            authenticate(c"workspace-test", "fixture", |_, _| 3),
            Outcome::Unavailable
        );
    }
    #[test]
    fn conversation_refuses_visible_or_repeated_prompts() {
        let mut secret = Prompt {
            secret: Some("example"),
            failed: false,
        };
        let data = ptr::from_mut(&mut secret).cast();
        let mut out = ptr::null_mut();
        let mut msg = Message {
            style: 2,
            text: ptr::null(),
        };
        unsafe {
            assert_eq!(
                converse(1, &mut ptr::from_ref(&msg), &mut out, data),
                PAM_CONV_ERR
            );
            assert!(secret.failed);
            let mut secret = Prompt {
                secret: Some("example"),
                failed: false,
            };
            let data = ptr::from_mut(&mut secret).cast();
            msg.style = 1;
            assert_eq!(converse(1, &mut ptr::from_ref(&msg), &mut out, data), 0);
            assert_eq!(CStr::from_ptr((*out).text), c"example");
            libc::free((*out).text.cast());
            libc::free(out.cast());
            assert_eq!(
                converse(1, &mut ptr::from_ref(&msg), &mut out, data),
                PAM_CONV_ERR
            );
        }
    }
}

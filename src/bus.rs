//! The phone's D-Bus, through libsystemd's small client.
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::null_mut;
use ui::api;
use ui::sys::{Lib, V};

pub type Handler = extern "C" fn(message: V, data: V, error: V) -> c_int;
api!(Sd {
    sd_bus_open_system(*mut V) -> c_int;
    sd_bus_open_user(*mut V) -> c_int;
    sd_bus_flush_close_unref(V) -> V;
    sd_bus_message_new_method_call(V, *mut V, *const c_char, *const c_char, *const c_char, *const c_char) -> c_int;
    sd_bus_message_new_method_return(V, *mut V) -> c_int;
    sd_bus_message_append_basic(V, c_char, *const c_void) -> c_int;
    sd_bus_message_open_container(V, c_char, *const c_char) -> c_int;
    sd_bus_message_close_container(V) -> c_int;
    sd_bus_message_read_basic(V, c_char, *mut c_void) -> c_int;
    sd_bus_message_is_method_call(V, *const c_char, *const c_char) -> c_int;
    sd_bus_message_unref(V) -> V;
    sd_bus_call(V, V, u64, V, *mut V) -> c_int;
    sd_bus_send(V, V, *mut u64) -> c_int;
    sd_bus_add_object(V, *mut V, *const c_char, Handler, V) -> c_int;
    sd_bus_request_name(V, *const c_char, u64) -> c_int;
    sd_bus_process(V, *mut V) -> c_int;
    sd_bus_wait(V, u64) -> c_int;
});

/// Who is called: the name on the bus, the object and the interface.
pub type Who = [&'static CStr; 3];
#[derive(Clone, Copy)]
pub enum Arg<'a> {
    Text(&'a CStr),
    Int(i32),
    Count(u32),
    Long(i64),
    /// A dictionary of settings without any.
    Nothing,
}
/// A connection. It stays on the thread that made it.
pub struct Bus(Sd, V);
impl Bus {
    /// The bus of the whole phone, or the one of the user's session.
    pub fn open(session: bool) -> Result<Bus, String> {
        let lib = Lib::open(c"libsystemd.so.0")?;
        let sd = Sd::load(|n| lib.sym(n))?;
        let mut bus = null_mut();
        // SAFETY: an out parameter
        match unsafe { (if session { sd.sd_bus_open_user } else { sd.sd_bus_open_system })(&mut bus) } {
            e if e < 0 => Err(format!("no D-Bus: {e}")),
            _ => Ok(Bus(sd, bus)),
        }
    }
    /// Waits for the answer, two seconds at most.
    pub fn call(&self, who: Who, method: &CStr, args: &[Arg]) -> Result<Answer, String> {
        let (sd, [to, path, interface]) = (&self.0, who.map(CStr::as_ptr));
        let (mut m, mut answer) = (null_mut(), null_mut());
        // SAFETY: every text ends in zero, every value is as long as its type letter says, and the message is freed once
        let e = unsafe {
            if (sd.sd_bus_message_new_method_call)(self.1, &mut m, to, path, interface, method.as_ptr()) < 0 {
                return Err("no message".into());
            }
            for a in args {
                match a {
                    Arg::Text(s) => (sd.sd_bus_message_append_basic)(m, b's' as _, s.as_ptr() as _),
                    Arg::Int(i) => (sd.sd_bus_message_append_basic)(m, b'i' as _, std::ptr::from_ref(i) as _),
                    Arg::Count(i) => (sd.sd_bus_message_append_basic)(m, b'u' as _, std::ptr::from_ref(i) as _),
                    Arg::Long(i) => (sd.sd_bus_message_append_basic)(m, b'x' as _, std::ptr::from_ref(i) as _),
                    Arg::Nothing => {
                        (sd.sd_bus_message_open_container)(m, b'a' as _, c"{sv}".as_ptr());
                        (sd.sd_bus_message_close_container)(m)
                    }
                };
            }
            let e = (sd.sd_bus_call)(self.1, m, 2_000_000, null_mut(), &mut answer);
            (sd.sd_bus_message_unref)(m);
            e
        };
        (e >= 0).then_some(Answer(*sd, answer)).ok_or_else(|| format!("{}: {e}", method.to_string_lossy()))
    }
    /// Answers calls to `name` with `handler`, until the connection breaks.
    pub fn serve(&self, name: &CStr, path: &CStr, handler: Handler, data: V) -> Result<(), String> {
        let check = |what: &str, e: c_int| if e < 0 { Err(format!("{what}: {e}")) } else { Ok(e) };
        // SAFETY: the texts end in zero, `data` is what the handler expects and outlives the connection
        unsafe {
            check("object", (self.0.sd_bus_add_object)(self.1, null_mut(), path.as_ptr(), handler, data))?;
            check("name", (self.0.sd_bus_request_name)(self.1, name.as_ptr(), 0))?; // another one has it: an error, no queue
            loop {
                if check("process", (self.0.sd_bus_process)(self.1, null_mut()))? == 0 {
                    check("wait", (self.0.sd_bus_wait)(self.1, u64::MAX))?;
                }
            }
        }
    }
    pub fn functions(&self) -> Sd {
        self.0
    }
}
impl Drop for Bus {
    fn drop(&mut self) {
        // SAFETY: ours, and not used any more
        unsafe { (self.0.sd_bus_flush_close_unref)(self.1) };
    }
}
/// What came back. Its values are read one after the other.
pub struct Answer(Sd, V);
impl Answer {
    pub fn text(&self) -> Option<String> {
        let mut p: *const c_char = std::ptr::null();
        // SAFETY: the text belongs to the message and is copied
        unsafe {
            let there = (self.0.sd_bus_message_read_basic)(self.1, b's' as _, std::ptr::from_mut(&mut p) as _) > 0;
            there.then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
        }
    }
    pub fn int(&self) -> Option<i32> {
        let mut i = 0;
        // SAFETY: room for the 4 bytes of an i
        (unsafe { (self.0.sd_bus_message_read_basic)(self.1, b'i' as _, std::ptr::from_mut(&mut i) as _) } > 0).then_some(i)
    }
    pub fn count(&self) -> Option<u32> {
        let mut i = 0u32;
        // SAFETY: room for the 4 bytes of a u
        (unsafe { (self.0.sd_bus_message_read_basic)(self.1, b'u' as _, std::ptr::from_mut(&mut i) as _) } > 0).then_some(i)
    }
    pub fn double(&self) -> Option<f64> {
        let mut d = 0.0f64;
        // SAFETY: room for the 8 bytes of a d
        (unsafe { (self.0.sd_bus_message_read_basic)(self.1, b'd' as _, std::ptr::from_mut(&mut d) as _) } > 0).then_some(d)
    }
}
impl Drop for Answer {
    fn drop(&mut self) {
        // SAFETY: ours, once
        unsafe { (self.0.sd_bus_message_unref)(self.1) };
    }
}

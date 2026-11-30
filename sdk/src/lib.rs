//! Build guest plugins for `wasm32-unknown-unknown`. Disable default features
//! when using only the message-transform ABI.

pub const ABI_VERSION: i32 = 1;
pub const MESSAGE_CAPACITY: usize = 65_536;
pub const EVENT_CAPACITY: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum MessageEvent {
    Send = 0,
    Receive = 1,
    Update = 2,
}

impl TryFrom<i32> for MessageEvent {
    type Error = ();

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Send),
            1 => Ok(Self::Receive),
            2 => Ok(Self::Update),
            _ => Err(()),
        }
    }
}

/// Export the ABI entry points for a handler of type
/// `fn(MessageEvent, &str) -> String`.
#[macro_export]
macro_rules! message_plugin {
    ($handler:path) => {
        static WORKSHOP_BUFFER: ::std::sync::Mutex<[u8; $crate::MESSAGE_CAPACITY]> =
            ::std::sync::Mutex::new([0; $crate::MESSAGE_CAPACITY]);

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_abi_version() -> i32 {
            $crate::ABI_VERSION
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_start() {}

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_buffer() -> *mut u8 {
            WORKSHOP_BUFFER.lock().unwrap().as_mut_ptr()
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_on_message(event: i32, length: i32) -> i32 {
            let (Ok(event), Ok(length)) = (
                $crate::MessageEvent::try_from(event),
                usize::try_from(length),
            ) else {
                return -1;
            };
            let mut buffer = WORKSHOP_BUFFER.lock().unwrap();
            let Some(input) = buffer.get(..length) else {
                return -1;
            };
            let Ok(text) = ::std::str::from_utf8(input) else {
                return -1;
            };
            let output = $handler(event, text);
            let Some(destination) = buffer.get_mut(..output.len()) else {
                return -1;
            };
            destination.copy_from_slice(output.as_bytes());
            output.len() as i32
        }
    };
}

#[cfg(feature = "json")]
pub use serde_json;

#[cfg(feature = "json")]
pub mod host;

/// Export the ABI entry points for a persistent JSON event handler of type
/// `fn(Value) -> Value`. Return `Value::Null` for unhandled events.
#[cfg(feature = "json")]
#[macro_export]
macro_rules! event_plugin {
    ($handler:path) => {
        static WORKSHOP_BUFFER: ::std::sync::Mutex<Vec<u8>> = ::std::sync::Mutex::new(Vec::new());

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_abi_version() -> i32 {
            $crate::ABI_VERSION
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_start() {}

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_buffer() -> *mut u8 {
            let mut buffer = WORKSHOP_BUFFER.lock().unwrap();
            buffer.resize($crate::EVENT_CAPACITY, 0);
            buffer.as_mut_ptr()
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn workshop_event(length: i32) -> i32 {
            let Ok(length) = usize::try_from(length) else {
                return -1;
            };
            let mut buffer = WORKSHOP_BUFFER.lock().unwrap();
            let Some(input) = buffer.get(..length) else {
                return -1;
            };
            let Ok(event) = $crate::serde_json::from_slice(input) else {
                return -1;
            };
            let Ok(output) = $crate::serde_json::to_vec(&$handler(event)) else {
                return -1;
            };
            let Some(destination) = buffer.get_mut(..output.len()) else {
                return -1;
            };
            destination.copy_from_slice(&output);
            output.len() as i32
        }
    };
}

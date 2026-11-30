//! Services available during general plugin events. Workshop enforces each
//! operation's permissions and callback requirements.

use crate::EVENT_CAPACITY;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    RequestTooLarge,
    Rejected,
    InvalidResponse,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "Workshop host calls require a WASM guest",
            Self::RequestTooLarge => "Workshop host request exceeds the ABI limit",
            Self::Rejected => {
                "Workshop rejected the host request or the response exceeded capacity"
            }
            Self::InvalidResponse => "Workshop returned an invalid response",
        })
    }
}

impl std::error::Error for Error {}

/// Call any ABI v1 operation with an explicit response buffer size in bytes.
/// Successful JSON null responses are returned as `Ok(Value::Null)`.
pub fn call(request: Value, capacity: usize) -> Result<Value, Error> {
    if capacity > EVENT_CAPACITY {
        return Err(Error::RequestTooLarge);
    }
    let input = serde_json::to_vec(&request).map_err(|_| Error::RequestTooLarge)?;
    if input.len() > EVENT_CAPACITY {
        return Err(Error::RequestTooLarge);
    }
    invoke(&input, capacity)
}

#[cfg(target_arch = "wasm32")]
fn invoke(input: &[u8], capacity: usize) -> Result<Value, Error> {
    #[link(wasm_import_module = "workshop")]
    unsafe extern "C" {
        fn call(ptr: *const u8, len: i32, out: *mut u8, capacity: i32) -> i32;
    }

    let mut output = vec![0; capacity];
    // The host reads and writes these buffers synchronously within their lengths.
    let length = unsafe {
        call(
            input.as_ptr(),
            input.len() as i32,
            output.as_mut_ptr(),
            capacity as i32,
        )
    };
    let length = usize::try_from(length).map_err(|_| Error::Rejected)?;
    let bytes = output.get(..length).ok_or(Error::InvalidResponse)?;
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidResponse)
}

#[cfg(not(target_arch = "wasm32"))]
fn invoke(_: &[u8], _: usize) -> Result<Value, Error> {
    Err(Error::Unavailable)
}

/// Read Unix time in seconds.
pub fn unix_time() -> Result<u64, Error> {
    call(json!({"op": "time"}), 32)?
        .as_u64()
        .ok_or(Error::InvalidResponse)
}

/// Read the saved boolean settings for this plugin.
pub fn settings() -> Result<BTreeMap<String, bool>, Error> {
    serde_json::from_value(call(json!({"op": "settings"}), EVENT_CAPACITY)?)
        .map_err(|_| Error::InvalidResponse)
}

/// Read a plugin-scoped JSON value. Missing keys return JSON null.
pub fn storage_get(key: &str) -> Result<Value, Error> {
    call(json!({"op": "storage_get", "key": key}), EVENT_CAPACITY)
}

/// Store a plugin-scoped JSON value.
pub fn storage_set(key: &str, value: Value) -> Result<(), Error> {
    match call(json!({"op": "storage_set", "key": key, "value": value}), 8)? {
        Value::Bool(true) => Ok(()),
        _ => Err(Error::InvalidResponse),
    }
}

//! OS keychain storage, replacing Electron `safeStorage` for the remembered
//! weather location.

use keyring::Entry;

use crate::config::WeatherLocation;

const SERVICE: &str = "hs-buddy";
const WEATHER_LOCATION_KEY: &str = "weather-location";
const WEATHER_CACHE_SECRET_KEY: &str = "weather-cache-key";

fn entry() -> Result<Entry, String> {
    Entry::new(SERVICE, WEATHER_LOCATION_KEY).map_err(|err| err.to_string())
}

fn cache_key_entry() -> Result<Entry, String> {
    Entry::new(SERVICE, WEATHER_CACHE_SECRET_KEY).map_err(|err| err.to_string())
}

fn decode_secret_hex(hex: &str) -> Option<[u8; 32]> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    let (pairs, _) = trimmed.as_bytes().as_chunks::<2>();
    for (idx, chunk) in pairs.iter().enumerate() {
        let pair = std::str::from_utf8(chunk).ok()?;
        out[idx] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

fn generate_secret() -> ([u8; 32], String) {
    let a = *uuid::Uuid::new_v4().as_bytes();
    let b = *uuid::Uuid::new_v4().as_bytes();
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(&a);
    out[16..].copy_from_slice(&b);
    let mut hex = String::with_capacity(64);
    for byte in out {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    (out, hex)
}

/// Load or create the OS-keychain secret used to key Weather/Pollen cache keys
/// so coordinate buckets cannot be dictionary-matched offline from disk cache files.
pub fn load_or_create_weather_cache_key() -> Result<[u8; 32], String> {
    let entry = cache_key_entry()?;
    match entry.get_password() {
        Ok(existing) => {
            if let Some(secret) = decode_secret_hex(&existing) {
                return Ok(secret);
            }
        }
        Err(keyring::Error::NoEntry) => {}
        Err(err) => return Err(err.to_string()),
    }
    let (secret, hex) = generate_secret();
    entry.set_password(&hex).map_err(|err| err.to_string())?;
    Ok(secret)
}

/// The remembered location: `Ok(None)` when the keychain has no entry,
/// `Err` when it could not be read (locked, unavailable, denied).
pub fn try_load_weather_location() -> Result<Option<WeatherLocation>, String> {
    match entry()?.get_password() {
        Ok(secret) => Ok(serde_json::from_str(&secret).ok()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// The remembered location, treating an unreadable keychain as empty.
pub fn load_weather_location() -> Option<WeatherLocation> {
    try_load_weather_location().ok().flatten()
}

pub fn save_weather_location(location: &WeatherLocation) -> Result<(), String> {
    let json = serde_json::to_string(location).map_err(|err| err.to_string())?;
    entry()?.set_password(&json).map_err(|err| err.to_string())
}

pub fn clear_weather_location() -> Result<(), String> {
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

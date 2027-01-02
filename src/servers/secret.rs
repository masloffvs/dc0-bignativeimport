//! A password or a key as it lies in the file. On Windows it is sealed with DPAPI: only the same account of the same
//! machine can open it, a copy of the file says nothing. Elsewhere there is no such thing to rely on (a server has no
//! keyring), so it is written as it is and the file is closed to others.

#[cfg(windows)]
use anyhow::Context;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

const SEALED: &str = "dpapi:";
const PLAIN: &str = "plain:";

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

/// Never shown, not even sealed
impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

impl Secret {
    pub fn seal(text: &str) -> Result<Self> {
        #[cfg(windows)]
        {
            let sealed = windows::protect(text.as_bytes())?;
            Ok(Self(format!("{SEALED}{}", sealed.iter().map(|byte| format!("{byte:02x}")).collect::<String>())))
        }
        #[cfg(not(windows))]
        {
            Ok(Self(format!("{PLAIN}{text}")))
        }
    }

    pub fn open(&self) -> Result<String> {
        if let Some(text) = self.0.strip_prefix(PLAIN) {
            return Ok(text.to_string());
        }
        let Some(hex) = self.0.strip_prefix(SEALED) else {
            bail!("a saved password or key cannot be read, save the server again");
        };
        #[cfg(windows)]
        {
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|at| hex.get(at..at + 2).and_then(|pair| u8::from_str_radix(pair, 16).ok()))
                .collect::<Option<Vec<u8>>>()
                .context("a saved password or key is damaged, save the server again")?;
            let opened = windows::unprotect(&bytes)?;
            String::from_utf8(opened).context("a saved password or key is damaged, save the server again")
        }
        #[cfg(not(windows))]
        {
            let _ = hex;
            bail!("this password or key was saved on Windows, save the server again")
        }
    }
}

#[cfg(windows)]
mod windows {
    use anyhow::{Result, bail};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

    fn blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
        Ok(CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(bytes.len())?,
            // The functions only read what comes in
            pbData: bytes.as_ptr().cast_mut(),
        })
    }

    /// Copies what Windows has allocated and gives it back
    ///
    /// # Safety
    /// `output` must be what one of the two functions has just filled
    unsafe fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        // SAFETY: the function has succeeded, so the pointer holds `cbData` bytes until it is freed here
        unsafe {
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            bytes
        }
    }

    pub fn protect(bytes: &[u8]) -> Result<Vec<u8>> {
        let input = blob(bytes)?;
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        // SAFETY: `input` points to `bytes`, which outlives the call; the other pointers are null or `output`
        unsafe {
            if CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output) == 0 {
                bail!("Windows cannot seal the password: {}", std::io::Error::last_os_error());
            }
            Ok(take(output))
        }
    }

    pub fn unprotect(bytes: &[u8]) -> Result<Vec<u8>> {
        let input = blob(bytes)?;
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
        // SAFETY: as in `protect`
        unsafe {
            if CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output) == 0 {
                bail!("a saved password or key was sealed by another Windows account or machine, save the server again");
            }
            Ok(take(output))
        }
    }
}

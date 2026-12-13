use windows::{
    Win32::Foundation::{CloseHandle, HANDLE},
    core::PCWSTR,
};

pub struct Handle(pub HANDLE);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}
pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
pub fn pcw(value: &[u16]) -> PCWSTR {
    PCWSTR(value.as_ptr())
}
pub fn string(value: &[u16]) -> String {
    String::from_utf16_lossy(&value[..value.iter().position(|v| *v == 0).unwrap_or(value.len())])
}
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Windows UTC")
        .as_millis() as i64
}
pub fn ticks(ft: windows::Win32::Foundation::FILETIME) -> i64 {
    ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
}
pub fn unix_ms(filetime: i64) -> i64 {
    filetime / 10_000 - 11_644_473_600_000
}
pub fn io_error(e: windows::core::Error) -> std::io::Error {
    std::io::Error::from_raw_os_error(e.code().0 & 0xffff)
}
pub fn hresult(code: u32) -> windows::core::HRESULT {
    windows::core::HRESULT(if code == 0 {
        0
    } else {
        (0x8007_0000 | (code & 0xffff)) as i32
    })
}

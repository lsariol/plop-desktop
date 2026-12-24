//! How this user writes dates and times, from Windows' regional settings.

use std::ptr::null;

use windows_sys::Win32::Globalization::{
    GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK, LOCALE_S1159, LOCALE_S2359, LOCALE_SLONGDATE,
    LOCALE_SSHORTTIME, LOCALE_STIMEFORMAT,
};

/// Patterns as Windows writes them, such as `dddd, d MMMM yyyy` and `h:mm tt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub long_date: String,
    pub short_time: String,
    pub long_time: String,
    /// What `tt` stands for before and after noon.
    pub halves: [String; 2],
    /// 0 for Monday to 6 for Sunday.
    pub first_day: u8,
}

/// None if Windows doesn't say, which it always should.
pub fn region() -> Option<Region> {
    Some(Region {
        long_date: setting(LOCALE_SLONGDATE)?,
        short_time: setting(LOCALE_SSHORTTIME)?,
        long_time: setting(LOCALE_STIMEFORMAT)?,
        halves: [setting(LOCALE_S1159)?, setting(LOCALE_S2359)?],
        first_day: setting(LOCALE_IFIRSTDAYOFWEEK)?.parse().ok()?,
    })
}

fn setting(kind: u32) -> Option<String> {
    // Windows' own limit is 80 characters.
    let mut text = [0; 100];
    // SAFETY: no name stands for this user's own settings, and the buffer is as long as given.
    let length = unsafe { GetLocaleInfoEx(null(), kind, text.as_mut_ptr(), text.len() as i32) };
    let length = usize::try_from(length).ok()?.checked_sub(1)?;
    String::from_utf16(&text[..length]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tells_how_dates_are_written() {
        let region = region().unwrap();
        assert!(region.long_date.contains('d') && region.long_date.contains('M'));
        assert!(region.short_time.to_lowercase().contains('h'));
        assert!(region.long_time.contains('s'));
        assert!(region.first_day < 7);
    }
}

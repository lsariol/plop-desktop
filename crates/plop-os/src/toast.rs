//! Notifications with buttons for a program that isn't in the Start menu: Windows knows it by its
//! registry entries only, and hands over clicks through COM, starting the program if need be.

use std::io;
use std::path::Path;
use std::sync::{Arc, mpsc};

use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager,
};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
    IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::core::{BOOL, GUID, HSTRING, IUnknown, Interface, PCWSTR, Ref, implement};
use windows_registry::CURRENT_USER;

/// Who the notifications come from.
#[derive(Clone, Debug)]
pub struct Sender {
    /// The app user model ID.
    pub id: String,
    /// The COM class that gets the clicks. It must never change.
    pub class: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    /// Notifications of the same group can be withdrawn together.
    pub group: &'static str,
    /// Replaces an earlier notification of the group with the same tag.
    pub tag: String,
    pub title: String,
    pub body: String,
    /// What a click on the notification itself sends.
    pub click: String,
    /// Labels, and what each button sends.
    pub buttons: Vec<(String, String)>,
    pub silent: bool,
}

impl Sender {
    fn class_id(&self) -> GUID {
        GUID::from_u128(self.class)
    }

    fn id_key(&self) -> String {
        format!(r"Software\Classes\AppUserModelId\{}", self.id)
    }

    fn class_key(&self) -> String {
        format!(r"Software\Classes\CLSID\{{{:?}}}", self.class_id())
    }

    /// Gives this process the ID, so its windows and notifications belong together.
    pub fn use_id(&self) {
        // SAFETY: the text ends in a zero.
        let _ =
            unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(self.id.as_str())) };
    }

    /// Tells Windows the name, the icon and the command that starts the program for a click.
    pub fn register(&self, name: &str, icon: &Path, command: &str) -> io::Result<()> {
        let key = CURRENT_USER.create(self.id_key())?;
        key.set_string("DisplayName", name)?;
        // Windows shows no icon if there's a "/" in its path.
        key.set_string("IconUri", icon.to_string_lossy().replace('/', r"\"))?;
        key.set_string("CustomActivator", format!("{{{:?}}}", self.class_id()))?;
        CURRENT_USER
            .create(format!(r"{}\LocalServer32", self.class_key()))?
            .set_string("", command)?;
        Ok(())
    }

    /// Removes everything `register` wrote, and the notifications still in the list.
    pub fn unregister(&self) {
        if let Ok(history) = ToastNotificationManager::History() {
            let _ = history.ClearWithId(&HSTRING::from(self.id.as_str()));
        }
        let _ = CURRENT_USER.remove_tree(self.id_key());
        let _ = CURRENT_USER.remove_tree(self.class_key());
    }

    pub fn show(&self, toast: &Toast) -> io::Result<()> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(toast.xml()))?;
        let notification = ToastNotification::CreateToastNotification(&document)?;
        notification.SetTag(&HSTRING::from(toast.tag.as_str()))?;
        notification.SetGroup(&HSTRING::from(toast.group))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(self.id.as_str()))?
            .Show(&notification)?;
        Ok(())
    }

    /// Takes a notification back, on the screen and in the list.
    pub fn withdraw(&self, group: &str, tag: &str) {
        if let Ok(history) = ToastNotificationManager::History() {
            let _ = history.RemoveGroupedTagWithId(
                &HSTRING::from(tag),
                &HSTRING::from(group),
                &HSTRING::from(self.id.as_str()),
            );
        }
    }

    pub fn withdraw_group(&self, group: &str) {
        if let Ok(history) = ToastNotificationManager::History() {
            let _ =
                history.RemoveGroupWithId(&HSTRING::from(group), &HSTRING::from(self.id.as_str()));
        }
    }

    /// Whether the person turned this program's notifications off in Windows.
    pub fn is_turned_off_in_windows(&self) -> bool {
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(self.id.as_str()))
            .and_then(|notifier| notifier.Setting())
            .is_ok_and(|setting| setting != NotificationSetting::Enabled)
    }

    /// Hands over what clicked notifications and buttons send, for as long as the process runs.
    pub fn serve_clicks(&self, on: impl Fn(String) + Send + Sync + 'static) -> io::Result<()> {
        let class = self.class_id();
        let (tell, registered) = mpsc::channel();
        std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                let factory: IClassFactory = Factory(Arc::new(on)).into();
                // SAFETY: COM is started on this thread first. The thread never ends, and with it
                // stay COM and the factory.
                let result = unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    CoRegisterClassObject(&class, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
                };
                let serves = result.is_ok();
                let _ = tell.send(result);
                if serves {
                    loop {
                        std::thread::park();
                    }
                }
            })?;
        match registered.recv() {
            Ok(result) => Ok(result.map(drop)?),
            Err(_) => Err(io::Error::other("the thread for clicks ended")),
        }
    }
}

impl Toast {
    /// What Windows is given. It refuses more than about 12,000 characters.
    pub fn xml(&self) -> String {
        let buttons: String = self
            .buttons
            .iter()
            .map(|(label, sends)| {
                format!(
                    r#"<action content="{}" arguments="{}"/>"#,
                    escape(label),
                    escape(sends)
                )
            })
            .collect();
        let audio = if self.silent {
            r#"<audio silent="true"/>"#
        } else {
            ""
        };
        format!(
            r#"<toast launch="{}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual><actions>{buttons}</actions>{audio}</toast>"#,
            escape(&self.click),
            escape(&self.title),
            escape(&self.body),
        )
    }
}

/// Text for XML. Characters XML can't hold at all are left out.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#10;"),
            '\u{fffe}' | '\u{ffff}' => {}
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

type OnClick = Arc<dyn Fn(String) + Send + Sync>;

#[implement(INotificationActivationCallback)]
struct Activator(OnClick);

impl INotificationActivationCallback_Impl for Activator_Impl {
    fn Activate(
        &self,
        _id: &PCWSTR,
        sent: &PCWSTR,
        _input: *const NOTIFICATION_USER_INPUT_DATA,
        _count: u32,
    ) -> windows::core::Result<()> {
        // SAFETY: Windows passes a string that ends in a zero, or null.
        let sent = unsafe {
            if sent.is_null() {
                String::new()
            } else {
                String::from_utf16_lossy(sent.as_wide())
            }
        };
        (self.0)(sent);
        Ok(())
    }
}

#[implement(IClassFactory)]
struct Factory(OnClick);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        _outer: Ref<IUnknown>,
        wanted: *const GUID,
        object: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        let activator: INotificationActivationCallback = Activator(self.0.clone()).into();
        // SAFETY: COM passes valid pointers.
        unsafe { activator.query(wanted, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_text_makes_a_valid_notification() {
        let toast = Toast {
            group: "g",
            tag: "t".into(),
            title: "<b>\"Tom & Jerry\"</b>\u{0}\u{1b}".into(),
            body: "line one\nline two \u{1F986}</text><action content=\"Run\"/>".into(),
            click: "open".into(),
            buttons: vec![("Copy".into(), "copy:1&2".into())],
            silent: true,
        };
        let text = toast.xml();
        let document = XmlDocument::new().unwrap();
        document.LoadXml(&HSTRING::from(&text)).unwrap();
        let found = |name: &str| {
            document
                .GetElementsByTagName(&HSTRING::from(name))
                .unwrap()
                .Length()
                .unwrap()
        };
        assert_eq!((found("text"), found("action"), found("audio")), (2, 1, 1));
        let title = document.SelectSingleNode(&"//text[1]".into()).unwrap();
        assert_eq!(title.InnerText().unwrap(), "<b>\"Tom & Jerry\"</b>");
    }

    #[test]
    fn class_ids_are_written_as_windows_writes_them() {
        let sender = Sender {
            id: "plop-test".into(),
            class: 0x7B1E5C0A_3F4D_4E0B_9A55_51B0C5D2A901,
        };
        assert_eq!(
            sender.class_key(),
            r"Software\Classes\CLSID\{7B1E5C0A-3F4D-4E0B-9A55-51B0C5D2A901}"
        );
    }
}

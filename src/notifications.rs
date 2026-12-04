use anyhow::{Result, bail};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use windows::{
    Foundation::TypedEventHandler,
    UI::Notifications::{
        KnownNotificationBindings, Management::UserNotificationListener, NotificationKinds,
        UserNotification,
    },
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::{
        Foundation::{E_POINTER, ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_FOUND},
        Storage::Packaging::Appx::GetCurrentPackageFullName,
        System::{SystemInformation::OSVERSIONINFOW, WinRT::RO_INIT_MULTITHREADED},
        UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
            KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_A, VK_CONTROL, VK_LWIN, VK_MENU, VK_N,
            VK_RWIN, VK_SHIFT,
        },
    },
};

mod activation;

pub use windows::UI::Notifications::Management::UserNotificationListenerAccessStatus as Access;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NoticeKey {
    pub id: u32,
    pub created: i64,
}

#[derive(Clone)]
pub struct Notice {
    pub key: NoticeKey,
    pub app: String,
    pub title: String,
    pub body: String,
}

#[derive(Default)]
pub struct NoticeArrivals(Option<HashSet<NoticeKey>>);

impl NoticeArrivals {
    pub fn update(&mut self, keys: impl IntoIterator<Item = NoticeKey>) -> bool {
        let current: HashSet<_> = keys.into_iter().collect();
        let has_new = self
            .0
            .as_ref()
            .is_some_and(|previous| !current.is_subset(previous));
        self.0 = Some(current);
        has_new
    }
}

pub struct Listener {
    pub handle: UserNotificationListener,
    dirty: Arc<AtomicBool>,
    token: Option<i64>,
}

impl Listener {
    pub fn new() -> Result<Self> {
        let handle = UserNotificationListener::Current()?;
        // A few Windows builds do not fire this event for every change. The UI
        // also reconciles snapshots periodically while access is allowed.
        let mut listener = Self {
            handle,
            dirty: Arc::new(AtomicBool::new(true)),
            token: None,
        };
        if listener.handle.GetAccessStatus() == Ok(Access::Allowed) {
            listener.subscribe();
        }
        Ok(listener)
    }

    pub fn take_change(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub fn subscribe(&mut self) {
        if self.token.is_some() {
            return;
        }
        let changed = self.dirty.clone();
        self.token = self
            .handle
            .NotificationChanged(&TypedEventHandler::new(move |_, _| {
                changed.store(true, Ordering::Release);
                Ok(())
            }))
            .ok();
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            let _ = self.handle.RemoveNotificationChanged(token);
        }
    }
}

pub async fn read(handle: &UserNotificationListener) -> Result<Vec<Notice>> {
    check_access(handle)?;
    let notifications = handle
        .GetNotificationsAsync(NotificationKinds::Toast)?
        .await?;
    let mut notices: Vec<_> = notifications
        .into_iter()
        .filter_map(|item| parse(&item).ok())
        .collect();
    notices.sort_by_key(|notice| std::cmp::Reverse((notice.key.created, notice.key.id)));
    Ok(notices)
}

pub fn remove(key: NoticeKey) -> Result<()> {
    let _apartment = crate::Apartment::enter(RO_INIT_MULTITHREADED)?;
    // Obtain the listener on the worker instead of sharing the UI apartment's handle.
    let handle = UserNotificationListener::Current()?;
    check_access(&handle)?;
    remove_current(&handle, key)
}

fn remove_current(handle: &UserNotificationListener, key: NoticeKey) -> Result<()> {
    // The notification may have expired or its ID may have been reused since
    // it was displayed. In either case the selected notification is gone.
    let current = match handle.GetNotification(key.id) {
        Ok(current) => current,
        Err(error)
            if error.code().is_ok()
                || error.code() == E_POINTER
                || error.code() == ERROR_NOT_FOUND.to_hresult() =>
        {
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    if current.CreationTime()?.UniversalTime == key.created {
        handle.RemoveNotification(key.id)?;
    }
    Ok(())
}

pub fn clear(keys: &[NoticeKey]) -> Result<()> {
    let _apartment = crate::Apartment::enter(RO_INIT_MULTITHREADED)?;
    let handle = UserNotificationListener::Current()?;
    check_access(&handle)?;
    // Some Windows 10 releases accept ClearNotifications without removing
    // third-party toasts from an unpackaged listener. Remove the visible set by ID.
    let mut first_error = None;
    for key in keys {
        if let Err(error) = remove_current(&handle, *key) {
            first_error.get_or_insert(error);
        }
    }
    let remaining = pollster::block_on(read(&handle))?;
    if remaining.iter().any(|notice| keys.contains(&notice.key)) {
        bail!("Windows 仍保留部分通知，请重试");
    }
    if let Some(error) = first_error {
        return Err(error.into());
    }
    Ok(())
}

fn check_access(handle: &UserNotificationListener) -> Result<()> {
    if handle.GetAccessStatus()? != Access::Allowed {
        bail!("Windows 通知读取权限已关闭");
    }
    Ok(())
}

pub fn open_notification_center() -> Result<()> {
    // The listener cannot invoke a toast. Its original actions stay in the Shell.
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    unsafe { RtlGetVersion(&mut version) }.ok()?;
    let shortcut = if version.dwBuildNumber >= 22000 {
        VK_N
    } else {
        VK_A
    };
    if [VK_LWIN, VK_RWIN, VK_CONTROL, VK_MENU, VK_SHIFT, shortcut]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
    {
        bail!("请松开键盘按键后重试");
    }
    let event = |key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let input = [
        event(VK_LWIN, KEYBD_EVENT_FLAGS(0)),
        event(shortcut, KEYBD_EVENT_FLAGS(0)),
        event(shortcut, KEYEVENTF_KEYUP),
        event(VK_LWIN, KEYEVENTF_KEYUP),
    ];
    let size = size_of::<INPUT>() as i32;
    let sent = unsafe { SendInput(&input, size) };
    if sent != input.len() as u32 {
        match sent {
            1 | 3 => unsafe { SendInput(&input[3..], size) },
            2 => unsafe { SendInput(&input[2..], size) },
            _ => 0,
        };
        bail!("Windows 未接受通知中心快捷键");
    }
    Ok(())
}

pub fn activate_in_center(notice: &Notice, deadline: Instant) -> Result<bool> {
    let _apartment = crate::Apartment::enter(RO_INIT_MULTITHREADED)?;
    let handle = UserNotificationListener::Current()?;
    let current = pollster::block_on(read(&handle))?;
    if !is_unique_notice(notice, &current) {
        return Ok(false);
    }
    activation::invoke_in_center(notice, deadline)
}

fn is_unique_notice(notice: &Notice, current: &[Notice]) -> bool {
    let body = notice.body.trim();
    let mut matches = current.iter().filter(|entry| {
        entry.app.trim() == notice.app.trim()
            && entry.title.trim() == notice.title.trim()
            // The native row can show just the main content and omit a secondary text field.
            && (body.is_empty()
                || entry.body.trim() == body
                || entry
                    .body
                    .trim()
                    .strip_prefix(body)
                    .is_some_and(|rest| rest.starts_with(" · ")))
    });
    matches
        .next()
        .is_some_and(|entry| entry.key == notice.key && entry.body.trim() == body)
        && matches.next().is_none()
}

fn parse(item: &UserNotification) -> Result<Notice> {
    let text = (|| {
        let visual = item.Notification()?.Visual()?;
        visual
            .GetBinding(&KnownNotificationBindings::ToastGeneric()?)?
            .GetTextElements()
    })()
    .ok();
    let mut text = text.into_iter().flatten().filter_map(|element| {
        let value = element.Text().ok()?.to_string_lossy();
        (!value.trim().is_empty()).then_some(value)
    });
    let app_info = item.AppInfo().ok();
    Ok(Notice {
        key: NoticeKey {
            id: item.Id()?,
            created: item.CreationTime()?.UniversalTime,
        },
        app: app_info
            .as_ref()
            .and_then(|info| info.DisplayInfo().ok())
            .and_then(|info| info.DisplayName().ok())
            .map_or_else(|| "Windows".into(), |name| name.to_string_lossy()),
        title: text.next().unwrap_or_else(|| "新通知".into()),
        body: text.collect::<Vec<_>>().join(" · "),
    })
}

pub fn has_package_identity() -> bool {
    let mut length = 0;
    unsafe { GetCurrentPackageFullName(&mut length, None) == ERROR_INSUFFICIENT_BUFFER }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_requires_one_matching_notification_with_the_original_key() {
        let notice = Notice {
            key: NoticeKey { id: 1, created: 1 },
            app: "Calendar".into(),
            title: "Meeting".into(),
            body: "Design review".into(),
        };
        let mut replacement = notice.clone();
        replacement.key.created = 2;
        assert!(is_unique_notice(&notice, std::slice::from_ref(&notice)));
        assert!(!is_unique_notice(
            &notice,
            std::slice::from_ref(&replacement)
        ));
        assert!(!is_unique_notice(
            &notice,
            &[notice.clone(), replacement.clone()]
        ));
        replacement.body.push_str(" · Room 2");
        assert!(!is_unique_notice(&notice, &[notice.clone(), replacement]));
    }

    #[test]
    fn only_additions_after_the_first_snapshot_count_as_new_notices() {
        let first = NoticeKey { id: 1, created: 1 };
        let second = NoticeKey { id: 2, created: 2 };
        let reused_id = NoticeKey { id: 1, created: 3 };
        let mut arrivals = NoticeArrivals::default();
        assert!(!arrivals.update([first, second]));
        assert!(!arrivals.update([second, first]));
        assert!(!arrivals.update([second]));
        assert!(arrivals.update([second, reused_id]));
        assert!(!arrivals.update([second, reused_id]));
    }
}

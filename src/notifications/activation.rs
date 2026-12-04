use super::Notice;
use anyhow::Result;
use std::{
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            SystemInformation::GetSystemWindowsDirectoryW,
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId},
        },
    },
    core::PWSTR,
};

pub(super) fn invoke_in_center(notice: &Notice, deadline: Instant) -> Result<bool> {
    let ui: IUIAutomation2 =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        ui.SetConnectionTimeout(300)?;
        ui.SetTransactionTimeout(300)?;
    }
    let list_id = automation_id(&ui, "MainListView")?;
    let mut center = None;
    while Instant::now() < deadline {
        let hwnd = unsafe { GetForegroundWindow() };
        if center.is_some_and(|previous| previous != hwnd) {
            break;
        }
        if center.is_some() || is_shell_window(hwnd) {
            // These automation IDs describe the Windows 10 Action Center tree.
            // If the shell exposes another layout, leave it open for manual use.
            if let Ok(list) = unsafe {
                ui.ElementFromHandle(hwnd)?
                    .FindFirst(TreeScope_Descendants, &list_id)
            } {
                center = Some(hwnd);
                if let Some(row) = matching_row(&ui, &list, notice)? {
                    let invoke = unsafe {
                        row.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
                    };
                    if Instant::now() >= deadline || unsafe { GetForegroundWindow() } != hwnd {
                        break;
                    }
                    unsafe { invoke.Invoke()? };
                    return Ok(true);
                }
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    Ok(false)
}

fn matching_row(
    ui: &IUIAutomation,
    list: &IUIAutomationElement,
    notice: &Notice,
) -> Result<Option<IUIAutomationElement>> {
    let title_id = automation_id(ui, "Title")?;
    let content_id = automation_id(ui, "Content")?;
    let walker = unsafe { ui.RawViewWalker()? };
    let titles = unsafe { list.FindAll(TreeScope_Descendants, &title_id)? };
    let mut matched = None;
    for index in 0..unsafe { titles.Length()? } {
        let title = unsafe { titles.GetElement(index)? };
        if unsafe { title.CurrentName()? }.to_string().trim() != notice.title.trim() {
            continue;
        }
        let row = unsafe { walker.GetParentElement(&title)? };
        if unsafe { row.CurrentControlType()? } != UIA_ListItemControlTypeId
            || unsafe { row.CurrentClassName()? }.to_string() != "ListViewItem"
            || unsafe { row.CurrentIsOffscreen()? }.as_bool()
            || !unsafe { row.CurrentIsEnabled()? }.as_bool()
        {
            continue;
        }
        let group = unsafe { walker.GetParentElement(&row)? };
        if unsafe { group.CurrentClassName()? }.to_string() != "ListViewHeaderItem"
            || child_text(&group, &title_id)?.trim() != notice.app.trim()
        {
            continue;
        }
        if child_text(&row, &content_id)?.trim() == notice.body.trim()
            && matched.replace(row).is_some()
        {
            return Ok(None);
        }
    }
    Ok(matched)
}

fn automation_id(ui: &IUIAutomation, id: &str) -> Result<IUIAutomationCondition> {
    Ok(unsafe { ui.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(id))? })
}

fn child_text(
    element: &IUIAutomationElement,
    condition: &IUIAutomationCondition,
) -> Result<String> {
    match unsafe { element.FindFirst(TreeScope_Children, condition) } {
        Ok(child) => Ok(unsafe { child.CurrentName()? }.to_string()),
        Err(error)
            if error.code().is_ok() || error.code() == windows::Win32::Foundation::E_POINTER =>
        {
            Ok(String::new())
        }
        Err(error) => Err(error.into()),
    }
}

fn is_shell_window(hwnd: HWND) -> bool {
    let mut class = [0; 64];
    let length = unsafe { GetClassNameW(hwnd, &mut class) };
    if length <= 0
        || String::from_utf16_lossy(&class[..length as usize]) != "Windows.UI.Core.CoreWindow"
    {
        return false;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut image = [0; 1024];
    let mut image_len = image.len() as u32;
    let path = unsafe {
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut image_len,
        );
        let _ = CloseHandle(process);
        result
    };
    let mut directory = [0; 1024];
    let dir_len = unsafe { GetSystemWindowsDirectoryW(Some(&mut directory)) } as usize;
    if path.is_err() || dir_len == 0 || dir_len >= directory.len() {
        return false;
    }
    let directory = String::from_utf16_lossy(&directory[..dir_len]);
    let expected = format!(
        "{}\\SystemApps\\ShellExperienceHost_cw5n1h2txyewy\\ShellExperienceHost.exe",
        directory.trim_end_matches('\\')
    );
    String::from_utf16_lossy(&image[..image_len as usize]).eq_ignore_ascii_case(&expected)
}

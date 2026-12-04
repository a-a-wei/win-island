use super::{Island, SURFACE, action, device_row, empty, status_line};
use crate::{
    desktop_tools,
    wifi::{self, SavedNetworks, SavedPassword},
};
use gpui_kit::{prelude::FluentBuilder, *};

pub(super) struct SavedWifiPanel {
    result: Option<anyhow::Result<SavedNetworks>>,
    copy_result: Option<Result<usize, String>>,
}

impl Island {
    pub(super) fn open_saved_wifi(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.saved_wifi_window
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let bounds = Bounds::centered(None, size(px(460.0), px(480.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("已保存的 Wi‑Fi 密码".into()),
                ..Default::default()
            }),
            is_minimizable: false,
            ..Default::default()
        };
        match cx.open_window(options, |_, cx| cx.new(SavedWifiPanel::new)) {
            Ok(handle) => self.saved_wifi_window = Some(handle),
            Err(error) => {
                self.wifi_status = format!("无法打开已保存的 Wi‑Fi 密码 · {error}");
                self.wifi_error = true;
                cx.notify();
            }
        }
    }
}

impl SavedWifiPanel {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { wifi::saved_networks() })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.result = Some(result);
                cx.notify();
            });
        })
        .detach();
        Self {
            result: None,
            copy_result: None,
        }
    }

    fn copy_password(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) {
        let Some(Ok(networks)) = &self.result else {
            return;
        };
        let Some(SavedPassword::SharedKey(password)) =
            networks.entries.get(index).map(|network| &network.password)
        else {
            return;
        };
        self.copy_result = Some(
            desktop_tools::copy_private_text(password, window)
                .map(|()| index)
                .map_err(|error| format!("复制失败 · {error}")),
        );
        cx.notify();
    }
}

impl Render for SavedWifiPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = match self.result.as_ref() {
            None => empty(
                "正在读取 Wi‑Fi 配置",
                "正在等待 Windows WLAN 服务返回结果。",
            ),
            Some(Err(error)) => empty("无法读取 Wi‑Fi 配置", format!("{error:#}")),
            Some(Ok(result)) => div()
                .flex()
                .flex_col()
                .gap_2()
                .when(result.incomplete, |list| {
                    list.child(status_line("部分网卡的配置无法读取。".into(), true))
                })
                .when(result.entries.is_empty(), |list| {
                    list.child(empty(
                        "暂无已保存的网络",
                        "Windows 未返回已保存的 Wi‑Fi 配置。",
                    ))
                })
                .children(result.entries.iter().enumerate().map(|(index, network)| {
                    let password = match &network.password {
                        SavedPassword::SharedKey(key) => key.as_str(),
                        SavedPassword::Protected => "Windows 未授予读取明文密码的权限",
                        SavedPassword::NoSharedKey => "无共享密码（开放或企业网络）",
                        SavedPassword::Unavailable => "无法读取密码",
                    };
                    let copyable = matches!(&network.password, SavedPassword::SharedKey(_));
                    let copied = matches!(self.copy_result, Some(Ok(copied)) if copied == index);
                    let button = action(
                        ("copy-wifi-password", index),
                        if copied { "已复制" } else { "复制" },
                        !copyable,
                    )
                    .when(copyable, |button| {
                        button.on_click(cx.listener(move |view, _, window, cx| {
                            view.copy_password(index, window, cx);
                        }))
                    });
                    device_row(network.name.clone(), password.to_owned(), button)
                })),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_3()
            .bg(rgb(SURFACE))
            .text_color(rgb(super::INK))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_sm().child("Windows 保存的 Wi‑Fi 网络"))
                    .child(
                        action("close-saved-wifi", "关闭", false).on_click(|_, window, _| {
                            window.remove_window();
                        }),
                    ),
            )
            .when_some(
                self.copy_result
                    .as_ref()
                    .and_then(|result| result.as_ref().err()),
                |panel, error| panel.child(status_line(error.clone(), true)),
            )
            .child(
                div()
                    .id("saved-wifi-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }
}

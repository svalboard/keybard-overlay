//! Windows: what the overlay's web view (WebView2) says about its page, for overlay.log and to
//! bring a lost page back (`keybard_overlay_core::page_health`).
//!
//! * A renderer that crashed, was killed or stopped answering: the host thread loads the page
//!   again (`Msg::RendererGone`), at once or after a pause if it keeps dying.
//! * A page that didn't load: logged.
//! * The page's console warnings and errors and uncaught exceptions: logged, through the web
//!   view's own DevTools events (the page itself has no channel to the app).

use crate::Msg;
use keybard_overlay_core::log::log;
use keybard_overlay_core::page_health::{Repeats, console_line, console_message};
use keybard_overlay_core::worker::monotonic;
use std::sync::mpsc::Sender;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    DevToolsProtocolEventReceivedEventHandler, NavigationCompletedEventHandler,
    ProcessFailedEventHandler, take_pwstr,
};
use windows::core::{BOOL, HSTRING, Interface, PWSTR};

fn kind_name(kind: COREWEBVIEW2_PROCESS_FAILED_KIND) -> &'static str {
    match kind {
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => "BrowserProcessExited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => "RenderProcessExited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => "RenderProcessUnresponsive",
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => "FrameRenderProcessExited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED => "GpuProcessExited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED => "UtilityProcessExited",
        _ => "OtherProcessExited",
    }
}

/// Starts watching the overlay's web view. Runs on the UI thread (inside `with_webview`).
pub fn watch(core: ICoreWebView2, tx: Sender<Msg>) {
    unsafe {
        let mut token = 0i64;
        // A renderer lost: load the page again (on the host thread, which logs and paces it).
        let lost = tx.clone();
        let handler = ProcessFailedEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            args.ProcessFailedKind(&mut kind)?;
            let mut code = 0i32;
            if let Ok(args2) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
                let _ = args2.ExitCode(&mut code);
            }
            let reload = matches!(
                kind,
                COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
            );
            if reload {
                let _ = lost.send(Msg::RendererGone(
                    kind_name(kind).to_string(),
                    i64::from(code),
                ));
            } else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                // The whole web view is gone: nothing here brings it back but a restart.
                log(&format!(
                    "overlay web view ended (BrowserProcessExited, exit code {code}); restart Keybard Overlay to show the overlay again"
                ));
            } else {
                // WebView2 starts these again by itself.
                log(&format!(
                    "overlay web view helper ended ({}, exit code {code})",
                    kind_name(kind)
                ));
            }
            Ok(())
        }));
        let _ = core.add_ProcessFailed(&handler, &mut token);

        // A page that didn't load.
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut ok = BOOL(0);
            args.IsSuccess(&mut ok)?;
            if !ok.as_bool() {
                let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                let _ = args.WebErrorStatus(&mut status);
                log(&format!(
                    "overlay page did not load (web error {})",
                    status.0
                ));
            }
            Ok(())
        }));
        let _ = core.add_NavigationCompleted(&handler, &mut token);

        // Console warnings and errors, and uncaught exceptions.
        let _ = core.CallDevToolsProtocolMethod(
            &HSTRING::from("Runtime.enable"),
            &HSTRING::from("{}"),
            None,
        );
        for event in ["Runtime.consoleAPICalled", "Runtime.exceptionThrown"] {
            let Ok(receiver) = core.GetDevToolsProtocolEventReceiver(&HSTRING::from(event)) else {
                continue;
            };
            let mut repeats = Repeats::default();
            let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(
                move |_sender, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut json = PWSTR::null();
                    args.ParameterObjectAsJson(&mut json)?;
                    let params: serde_json::Value =
                        serde_json::from_str(&take_pwstr(json)).unwrap_or_default();
                    if let Some((kind, text, path, line)) = console_message(event, &params)
                        && repeats.fresh(&text, monotonic())
                    {
                        log(&console_line(kind, &text, &path, line));
                    }
                    Ok(())
                },
            ));
            let _ = receiver.add_DevToolsProtocolEventReceived(&handler, &mut token);
        }
    }
}

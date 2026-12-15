//! Qt-side apply glue for the remote session link. Mirrors the REST API config flow:
//! validate, persist to `kwin_rules.json`, push qproperties, hot-restart the service.

use core::pin::Pin;
use cxx_qt::CxxQtType;
use cxx_qt_lib::QString;

use crate::bridge::device_controller::{is_ui_test_suite_env, qobject, record_system_event};
use crate::remote_link::{
    parse_remote_ids, parse_viewer, viewer_has_filter, RemoteLinkConfig, RemoteLinkMode,
    DEFAULT_LISTEN_ADDRESS, MAX_REMOTE_ID_LENGTH,
};

/// Validates and applies a new Remote link configuration from the settings UI.
pub fn apply_remote_link_config_impl(
    mut controller: Pin<&mut qobject::DeviceController>,
    mode: QString,
    host: QString,
    port: i32,
    listen_address: QString,
    viewer_apps: QString,
    viewer_titles: QString,
    viewer_ids: QString,
    secret: QString,
    sender_id: QString,
) -> bool {
    let parsed_mode = RemoteLinkMode::from_str(&mode.to_string());
    let clean_host = host.to_string().trim().to_string();
    let clean_port = if (1..=65535).contains(&port) {
        port as u16
    } else {
        0
    };
    let clean_listen = {
        let trimmed = listen_address.to_string().trim().to_string();
        if trimmed.is_empty() {
            DEFAULT_LISTEN_ADDRESS.to_string()
        } else {
            trimmed
        }
    };
    let clean_viewer_apps = viewer_apps.to_string().trim().to_string();
    let clean_viewer_titles = viewer_titles.to_string().trim().to_string();
    let clean_viewer_ids = viewer_ids.to_string().trim().to_string();
    let clean_secret = secret.to_string();
    let clean_sender_id = sender_id.to_string().trim().to_string();

    let validation_error: Option<String> = if parsed_mode == RemoteLinkMode::Off {
        None
    } else if clean_port == 0 {
        Some("port must be between 1 and 65535".to_string())
    } else if parsed_mode == RemoteLinkMode::Remote && clean_host.is_empty() {
        Some("Remote mode needs a destination address".to_string())
    } else if clean_sender_id.chars().count() > MAX_REMOTE_ID_LENGTH {
        Some(format!(
            "sender ID must be at most {MAX_REMOTE_ID_LENGTH} characters"
        ))
    } else if clean_sender_id.contains(',') {
        Some(
            "sender ID cannot contain commas (they separate entries in the receiver's ID list)"
                .to_string(),
        )
    } else if parsed_mode == RemoteLinkMode::Local {
        let viewer = parse_viewer(&clean_viewer_apps, &clean_viewer_titles);
        if !viewer_has_filter(&viewer) {
            Some("Local mode needs at least one viewer app/title filter".to_string())
        } else if let Some(too_long) = parse_remote_ids(&clean_viewer_ids)
            .into_iter()
            .find(|id| id.chars().count() > MAX_REMOTE_ID_LENGTH)
        {
            Some(format!(
                "sender ID '{too_long}' must be at most {MAX_REMOTE_ID_LENGTH} characters"
            ))
        } else {
            None
        }
    } else {
        None
    };
    if let Some(err) = validation_error {
        let msg = format!("✗ Remote link: {err}");
        record_system_event("WARN", "REMOTE_LINK", &msg);
        controller.as_mut().set_status_message(QString::from(&msg));
        return false;
    }

    {
        let rust = controller.as_mut().rust_mut().get_mut();
        if let Ok(mut sw) = rust.switcher_state.lock() {
            sw.remote_link_mode = parsed_mode.as_str().to_string();
            sw.remote_link_host = clean_host.clone();
            sw.remote_link_port = clean_port;
            sw.remote_link_listen_address = clean_listen.clone();
            sw.remote_link_viewer_apps = clean_viewer_apps.clone();
            sw.remote_link_viewer_titles = clean_viewer_titles.clone();
            sw.remote_link_viewer_ids = clean_viewer_ids.clone();
            sw.remote_link_sender_id = clean_sender_id.clone();
            sw.remote_link_secret = clean_secret.clone();
            if let Err(e) = sw.save_to_disk() {
                record_system_event(
                    "WARN",
                    "CONFIG",
                    format!("Failed saving Remote link config to disk: {e}"),
                );
            }
        }
    }

    controller
        .as_mut()
        .set_remote_link_mode(QString::from(parsed_mode.as_str()));
    controller
        .as_mut()
        .set_remote_link_host(QString::from(&clean_host));
    controller.as_mut().set_remote_link_port(clean_port as i32);
    controller
        .as_mut()
        .set_remote_link_listen_address(QString::from(&clean_listen));
    controller
        .as_mut()
        .set_remote_link_viewer_apps(QString::from(&clean_viewer_apps));
    controller
        .as_mut()
        .set_remote_link_viewer_titles(QString::from(&clean_viewer_titles));
    controller
        .as_mut()
        .set_remote_link_viewer_ids(QString::from(&clean_viewer_ids));
    controller
        .as_mut()
        .set_remote_link_secret(QString::from(&clean_secret));
    controller
        .as_mut()
        .set_remote_link_sender_id(QString::from(&clean_sender_id));

    if is_ui_test_suite_env() {
        controller
            .as_mut()
            .set_remote_link_status(QString::from("Disabled (UI test mode)"));
        return true;
    }

    let config = RemoteLinkConfig {
        mode_str: parsed_mode.as_str().to_string(),
        host: clean_host,
        port: clean_port,
        listen_address: clean_listen,
        viewer_apps: clean_viewer_apps,
        viewer_titles: clean_viewer_titles,
        viewer_ids: clean_viewer_ids,
        sender_id: clean_sender_id,
        secret: clean_secret,
    };
    // Capture before the restart: starting the link overwrites the live mode.
    let previous_mode = crate::remote_link::mode();
    match crate::remote_link::start_or_restart_remote_link(&config) {
        Ok(status) => {
            controller
                .as_mut()
                .set_remote_link_status(QString::from(&status));
            // Entering/leaving Remote (lite) mode changes the hardware
            // requirements, so reload the device/profile state accordingly.
            // Local and Remote profile sets are separate: the local set is
            // stashed (hidden) while Remote mode is active and restored on
            // the way back.
            if previous_mode != parsed_mode {
                match parsed_mode {
                    crate::remote_link::RemoteLinkMode::Remote => {
                        controller.as_mut().stash_local_profiles_for_remote();
                        controller.as_mut().load_remote_lite_state();
                    }
                    _ => {
                        controller.as_mut().restore_local_profiles_after_remote();
                        controller.as_mut().refresh_device();
                    }
                }
            }
            let msg = format!("✓ Remote link: {status}");
            record_system_event("INFO", "REMOTE_LINK", &msg);
            controller.as_mut().sync_event_log_properties();
            controller.as_mut().set_status_message(QString::from(&msg));
            true
        }
        Err(err) => {
            let err_status = format!("Error: {err}");
            controller
                .as_mut()
                .set_remote_link_status(QString::from(&err_status));
            let msg = format!("✗ Remote link failed: {err}");
            record_system_event("ERROR", "REMOTE_LINK", &msg);
            controller.as_mut().sync_event_log_properties();
            controller.as_mut().set_status_message(QString::from(&msg));
            false
        }
    }
}

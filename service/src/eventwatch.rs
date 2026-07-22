use std::ffi::c_void;
use std::sync::mpsc::{channel, Receiver, Sender};

use windows::core::HSTRING;
use windows::Win32::System::EventLog::{
    EvtRender, EvtSubscribe, EvtSubscribeActionDeliver, EvtSubscribeActionError,
    EvtSubscribeToFutureEvents, EvtRenderEventXml, EVT_HANDLE, EVT_SUBSCRIBE_NOTIFY_ACTION,
};

#[derive(Debug, Clone)]
pub struct WatcherEvent {
    pub event_id: u32,
    pub time_created: Option<String>,
}

/// Owns the live `EvtSubscribe` subscription handle. Dropping it unsubscribes.
pub struct Subscription {
    handle: EVT_HANDLE,
    // Keeps the Sender alive for as long as the subscription (and therefore the raw pointer
    // handed to the callback as usercontext) is alive.
    _sender: Box<Sender<WatcherEvent>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::EventLog::EvtClose(self.handle);
        }
    }
}

const IDS: [u32; 4] = [4800, 4801, 4802, 4803];

pub fn subscribe() -> anyhow::Result<(Subscription, Receiver<WatcherEvent>)> {
    let (tx, rx) = channel::<WatcherEvent>();
    let sender = Box::new(tx);
    let context = sender.as_ref() as *const Sender<WatcherEvent> as *const c_void;

    let query = HSTRING::from(format!(
        "*[System[({})]]",
        IDS.iter()
            .map(|id| format!("EventID={id}"))
            .collect::<Vec<_>>()
            .join(" or ")
    ));
    let channel_path = HSTRING::from("Security");

    let handle = unsafe {
        EvtSubscribe(
            None,
            None,
            &channel_path,
            &query,
            None,
            Some(context),
            Some(callback),
            EvtSubscribeToFutureEvents.0,
        )?
    };

    Ok((
        Subscription {
            handle,
            _sender: sender,
        },
        rx,
    ))
}

unsafe extern "system" fn callback(
    action: EVT_SUBSCRIBE_NOTIFY_ACTION,
    usercontext: *const c_void,
    event: EVT_HANDLE,
) -> u32 {
    if action == EvtSubscribeActionError {
        return 0;
    }
    if action != EvtSubscribeActionDeliver {
        return 0;
    }

    let sender = &*(usercontext as *const Sender<WatcherEvent>);
    if let Some(xml) = render_event_xml(event) {
        if let Some(id_text) = extract_element_text(&xml, "EventID") {
            if let Ok(event_id) = id_text.trim().parse::<u32>() {
                if IDS.contains(&event_id) {
                    let time_created = extract_attribute(&xml, "TimeCreated", "SystemTime");
                    let _ = sender.send(WatcherEvent {
                        event_id,
                        time_created,
                    });
                }
            }
        }
    }

    0
}

fn render_event_xml(event: EVT_HANDLE) -> Option<String> {
    let mut buffer_used: u32 = 0;
    let mut property_count: u32 = 0;
    unsafe {
        let _ = EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            0,
            None,
            &mut buffer_used,
            &mut property_count,
        );
    }
    if buffer_used == 0 {
        return None;
    }

    let mut buffer = vec![0u16; (buffer_used as usize).div_ceil(2)];
    let result = unsafe {
        EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            buffer_used,
            Some(buffer.as_mut_ptr() as *mut c_void),
            &mut buffer_used,
            &mut property_count,
        )
    };
    if result.is_err() {
        return None;
    }

    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

fn extract_element_text(xml: &str, tag: &str) -> Option<String> {
    let open_needle = format!("<{tag}");
    let start = xml.find(&open_needle)?;
    let after_open = xml[start..].find('>')? + start + 1;
    let close_needle = format!("</{tag}>");
    let end = xml[after_open..].find(&close_needle)? + after_open;
    Some(xml[after_open..end].trim().to_string())
}

fn extract_attribute(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let open_needle = format!("<{tag} ");
    let start = xml.find(&open_needle)?;
    let tag_end = xml[start..].find('>')? + start;
    let tag_str = &xml[start..tag_end];
    let attr_needle = format!("{attr}=\"");
    let attr_start = tag_str.find(&attr_needle)? + attr_needle.len();
    let attr_end = tag_str[attr_start..].find('"')? + attr_start;
    Some(tag_str[attr_start..attr_end].to_string())
}

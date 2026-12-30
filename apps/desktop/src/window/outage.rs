// A standalone, network-disabled connection panel. Its address field can only
// cancel a retry. It never supplies the origin used to load credentials.
use super::*;
use crate::{
    recovery::{Issue, RETRY},
    startup::Decision,
};
use std::time::Instant;
use tao::event_loop::EventLoop;

#[derive(Default)]
pub struct Startup(Option<EventLoop<Input>>);

impl Startup {
    pub(super) fn events(self) -> EventLoop<Input> {
        self.0
            .unwrap_or_else(|| EventLoopBuilder::with_user_event().build())
    }

    pub fn wait(&mut self, issue: Issue, origin: &str) -> Result<Decision> {
        let events = self
            .0
            .get_or_insert_with(|| EventLoopBuilder::with_user_event().build());
        let win = WindowBuilder::new()
            .with_title("Connect Checklist")
            .with_inner_size(LogicalSize::new(500, 260))
            .build(events)?;
        let proxy = events.create_proxy();
        let builder = WebViewBuilder::new()
            .with_incognito(true)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_html(panel(issue, origin))
            .with_ipc_handler(move |request| {
                let _ = proxy.send_event(Input::Startup(request.into_body()));
            });
        #[cfg(target_os = "linux")]
        let _web = {
            use tao::platform::unix::WindowExtUnix;
            use wry::WebViewBuilderExtUnix;
            builder.build_gtk(win.default_vbox().expect("desktop container"))?
        };
        #[cfg(not(target_os = "linux"))]
        let _web = builder.build(&win)?;
        let mut delay = Delay::new(Instant::now(), issue);
        let mut result = Decision::Cancel;
        events.run_return(|event, _, flow| {
            let input = match event {
                Event::UserEvent(Input::Startup(value)) => value,
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => "cancel".into(),
                Event::WindowEvent {
                    event: WindowEvent::Focused(true),
                    ..
                } if delay.started.elapsed() > Duration::from_secs(1) => "wake".into(),
                _ => String::new(),
            };
            if let Some(choice) = delay.decide(Instant::now(), &input) {
                result = choice;
                *flow = ControlFlow::Exit;
            } else {
                *flow = delay.next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
            }
        });
        Ok(result)
    }
}

struct Delay {
    started: Instant,
    next: Option<Instant>,
    edited: bool,
    issue: Issue,
}

impl Delay {
    fn new(now: Instant, issue: Issue) -> Self {
        let next = if issue.automatic() {
            Some(now + RETRY)
        } else if issue == Issue::Locked {
            Some(now + Duration::from_secs(1))
        } else {
            None
        };
        Self {
            started: now,
            next,
            edited: false,
            issue,
        }
    }
    fn decide(&mut self, now: Instant, input: &str) -> Option<Decision> {
        match input {
            "edit" => {
                self.edited = true;
                self.next = None;
            }
            "cancel" => return Some(Decision::Cancel),
            "retry" => return Some(Decision::Retry),
            "wake" if !self.edited => return Some(Decision::Retry),
            _ => {}
        }
        if self.next.is_some_and(|deadline| now >= deadline) {
            if self.issue == Issue::Locked && crate::platform::lifecycle::locked() {
                self.next = Some(now + Duration::from_secs(1));
            } else {
                return Some(Decision::Retry);
            }
        }
        None
    }
}

fn panel(issue: Issue, origin: &str) -> String {
    let escaped = origin
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;");
    let detail = if issue.automatic() {
        "Retrying every ten seconds."
    } else {
        ""
    };
    format!(
        r#"<!doctype html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'">
<style>:root{{font:16px system-ui;color-scheme:light dark}}body{{margin:1.5rem}}input{{width:95%}}button,input{{padding:6px}}</style>
<p>{}</p><label>Paired server<input value="{}"></label>
<p id="note">{detail}</p><button id="retry">Reconnect</button> <button id="close">Close</button>
<script>const retry=document.querySelector('#retry'), field=document.querySelector('input'), send=s=>window.ipc.postMessage(s);
field.oninput=()=>{{send('edit');retry.disabled=field.value!==field.defaultValue;
document.querySelector('#note').textContent='Retries paused. Use the paired address to reconnect.'}};
retry.onclick=()=>send('retry');document.querySelector('#close').onclick=()=>send('cancel');
</script>"#,
        issue.message(),
        escaped
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initial_failure_retries_each_ten_seconds_but_never_while_editing() {
        let start = Instant::now();
        for i in 0..3 {
            let tick = start + RETRY * i;
            let mut delay = Delay::new(tick, Issue::Offline);
            assert!(
                delay
                    .decide(tick + RETRY - Duration::from_millis(1), "")
                    .is_none()
            );
            assert!(matches!(
                delay.decide(tick + RETRY, ""),
                Some(Decision::Retry)
            ));
        }
        let mut delay = Delay::new(start, Issue::InvalidReply);
        assert!(delay.decide(start, "edit").is_none());
        assert!(delay.decide(start + RETRY * 3, "wake").is_none());
        assert!(matches!(
            delay.decide(start + RETRY * 4, "cancel"),
            Some(Decision::Cancel)
        ));
        let mut trust = Delay::new(start, Issue::Certificate);
        assert!(trust.decide(start + RETRY * 2, "").is_none());
        assert!(matches!(
            trust.decide(start + RETRY * 2, "retry"),
            Some(Decision::Retry)
        ));
    }
}

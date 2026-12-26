//! Tests of the rules for a page (docs/stage-10-browser.md), at least one for each. The pages send a
//! beacon before and after an attempt, so a page that never ran cannot pass, and the line in Bridge's
//! log shows that the rule itself refused the attempt. See `browser_rig.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustix::process::Signal;

use super::browser::Timing;
use super::browser_rig::{Opened, Ports, Reply, Rig, descendants, log, page, renderers, runs, signal, wait};
use crate::browser::PAGE_FAILED;

/// The log says that `what` was refused.
fn refused(what: &str) {
    let line = format!("{what} was refused");
    assert!(log().contains(&line), "the log does not say \"{line}\":\n{}", log());
}

fn page_fails(rig: &Rig, page: &Opened) {
    assert!(
        wait(Duration::from_secs(30), || page.failure_code().is_some()),
        "the page is {:?}; beacons {:?}",
        page.status(),
        rig.beacons()
    );
    assert_eq!(page.failure_code(), Some(PAGE_FAILED));
    assert!(page.frame().is_none());
}

/// Not even a connection came to Bridge's port.
fn bridge_untouched(rig: &Rig, what: &str) {
    let asked: Vec<String> = rig.bridge.requests().into_iter().map(|request| request.path).collect();
    assert_eq!(
        rig.bridge.connections(),
        0,
        "{what}: connections came to Bridge's port, with the requests {asked:?}"
    );
}

// ---- the main address

/// Closes a known gap of Windows (ADR-014): there the request of a redirect may still be sent.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_main_page_redirected_to_bridges_port_is_refused_before_it_connects() {
    let rig = Rig::new(|path, ports| {
        let host = match path.split('?').next()? {
            "/ip" => "127.0.0.1",
            "/name" => "localhost",
            "/number" => "2130706433",
            "/six" => "[::1]",
            _ => return None,
        };
        Some(Reply::redirect(&format!("http://{host}:{}/secret", ports.bridge)))
    });
    // Another query each time: a page that failed waits before it opens again.
    for round in 0..4 {
        for path in ["/ip", "/name", "/number", "/six"] {
            let address = format!("{path}?{round}");
            let page = rig.open(&address);
            page_fails(&rig, &page);
            assert!(rig.site.saw(&address), "{address}: the page was never asked for");
        }
    }
    refused("a navigation of the page");
    bridge_untouched(&rig, "a redirect of the page");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_cannot_send_itself_to_other_kinds_of_address() {
    let rig = Rig::new(|path, ports| {
        // The page that must not be shown tells the site that it was.
        let probe = format!("<img src=http://127.0.0.1:{}/b/other-page-shown>", ports.site);
        let to = match path {
            "/data" => format!("'data:text/html,{probe}'"),
            "/file" => "'file:///etc/hostname'".to_owned(),
            "/chrome" => "'chrome://version'".to_owned(),
            "/blob" => format!("URL.createObjectURL(new Blob(['{probe}'],{{type:'text/html'}}))"),
            _ => return None,
        };
        let name = path.trim_start_matches('/');
        Some(page(&format!(
            "await b('try-{name}');location.href={to};await sleep(1200);await b('stayed-{name}');"
        )))
    });
    for name in ["data", "file", "chrome", "blob"] {
        let opened = rig.open(&format!("/{name}"));
        // Either the engine refused it and the page stays, or the rule did and the page left the air.
        assert!(
            wait(Duration::from_secs(30), || opened.failure_code().is_some()
                || rig.ran(&format!("stayed-{name}"))),
            "{name}: {:?}",
            opened.status()
        );
        assert!(rig.ran(&format!("try-{name}")), "{name}: the page never ran");
        assert!(
            opened.failure_code() == Some(PAGE_FAILED) || opened.is_live(),
            "{name}: {:?}",
            opened.status()
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    assert!(!rig.ran("other-page-shown"), "another kind of page was shown");
    refused("a navigation of the page");
}

/// The page goes to another page by itself, which is allowed, and that one leads to Bridge.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_cannot_send_itself_to_bridges_port() {
    let rig = Rig::new(|path, ports| {
        (path == "/go").then(|| {
            page(&format!(
                "location.href='http://127.0.0.1:{}/x';await sleep(1500);",
                ports.bridge
            ))
        })
    });
    let opened = rig.open("/go");
    assert!(
        wait(Duration::from_secs(30), || rig.ran("done")),
        "{:?}",
        opened.status()
    );
    refused("a navigation of the page");
    bridge_untouched(&rig, "a navigation");
}

// ---- frames

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_frame_may_only_go_to_web_and_inline_addresses() {
    let rig = Rig::new(|path, ports| match path {
        "/frames" => Some(page(&format!(
            "const add=(u)=>{{const f=document.createElement('iframe');f.src=u;document.body.append(f)}};\
             add('http://127.0.0.1:{site}/inner');\
             add('data:text/html,<img src=\\'http://127.0.0.1:{site}/b/data-frame-loaded\\'>');\
             add('about:blank');\
             add('moonbase-test-nothing:from-frame');\
             add('http://127.0.0.1:{bridge}/frame-to-bridge');\
             await sleep(1500);",
            site = ports.site,
            bridge = ports.bridge,
        ))),
        "/inner" => Some(Reply::html(&format!(
            "<img src='http://127.0.0.1:{}/b/inner-loaded'>",
            ports.site
        ))),
        _ => None,
    });
    let opened = rig.run("/frames");
    assert!(rig.ran("inner-loaded"), "a web frame is refused");
    assert!(rig.ran("data-frame-loaded"), "a data: frame is refused");
    refused("a navigation of a frame");
    bridge_untouched(&rig, "a frame");
    assert!(opened.is_live(), "a refused frame took the page away");
}

// ---- windows, downloads, permissions, screen, programs, dialogs

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_popup_opens_no_window() {
    // Chromium itself refuses a window nobody clicked for. Without that the rule has to do it.
    let timing = Timing {
        switches: "disable-popup-blocking",
        ..Timing::default()
    };
    let rig = Rig::with_timing(timing, |path, _| {
        (path == "/popup").then(|| {
            page(
                "const w=window.open('/popup-target-plain');await b('open-gave-'+(w?'window':'null'));\
                 const a=document.createElement('a');a.href='/popup-target-link';a.target='_blank';\
                 document.body.append(a);a.click();await sleep(1000);",
            )
        })
    });
    let opened = rig.run("/popup");
    assert!(rig.ran("open-gave-null"), "{:?}", rig.beacons());
    assert!(!rig.site.saw("/popup-target"), "a popup loaded its page");
    refused("a new window");
    assert!(opened.is_live());
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_download_is_cancelled() {
    let name = format!("moonbase-bridge-test-{}.bin", std::process::id());
    let link = name.clone();
    let rig = Rig::new(move |path, _| match path {
        "/download" => Some(page(&format!(
            "const a=document.createElement('a');a.href='/file.bin';a.download='{link}';\
             document.body.append(a);a.click();await sleep(1500);await b('after-click');"
        ))),
        "/file.bin" => Some(
            Reply::of(200, "application/octet-stream", b"not a real file")
                .with("Content-Disposition", "attachment; filename=\"x.bin\""),
        ),
        _ => None,
    });
    let opened = rig.run("/download");
    assert!(rig.ran("after-click"));
    refused("a download");
    assert!(opened.is_live(), "{:?}", opened.status());
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).expect("HOME");
    for folder in [home.join("Downloads"), home, std::env::temp_dir(), rig.folder.clone()] {
        assert!(!folder.join(&name).exists(), "a file came to {}", folder.display());
    }
}

/// A page that is itself a download has no document and fails.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn an_address_that_is_a_download_fails() {
    let rig = Rig::new(|path, _| {
        (path == "/file.bin")
            .then(|| Reply::of(200, "application/octet-stream", b"x").with("Content-Disposition", "attachment"))
    });
    let opened = rig.open("/file.bin");
    page_fails(&rig, &opened);
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn permissions_are_denied() {
    // A computer without a camera answers `NotFoundError` before anybody is asked. These devices make
    // the engine ask; they give no permission.
    let timing = Timing {
        switches: "use-fake-device-for-media-stream",
        ..Timing::default()
    };
    let rig = Rig::with_timing(timing, |path, ports| match path {
        "/permissions" => Some(page(&format!(
            "const ask=async(n,f)=>{{const r=await Promise.race([Promise.resolve().then(f)\
               .then(()=>'granted',(e)=>'refused-'+(e.name||e.code)),sleep(3000).then(()=>'silent')]);await b(n+'-'+r)}};\
             await ask('notification',()=>Notification.requestPermission().then((p)=>{{if(p!=='granted')throw{{name:p}}}}));\
             await ask('camera',()=>navigator.mediaDevices.getUserMedia({{video:true}}));\
             await ask('microphone',()=>navigator.mediaDevices.getUserMedia({{audio:true}}));\
             await ask('position',()=>new Promise((y,n)=>navigator.geolocation.getCurrentPosition(y,n)));\
             await ask('clipboard',()=>navigator.clipboard.readText());\
             await ask('midi',()=>navigator.requestMIDIAccess({{sysex:true}}));\
             await ask('fonts',()=>queryLocalFonts());\
             const f=document.createElement('iframe');f.allow='geolocation';\
             f.src='http://localhost:{site}/permission-frame';document.body.append(f);await sleep(1500);",
            site = ports.site,
        ))),
        "/permission-frame" => Some(Reply::html(&format!(
            "<script>const s=(n)=>{{new Image().src='http://127.0.0.1:{}/b/frame-position-'+n}};\
             navigator.geolocation.getCurrentPosition(()=>s('granted'),(e)=>s('refused-'+e.code))</script>",
            ports.site
        ))),
        _ => None,
    });
    rig.run("/permissions");
    let beacons = rig.beacons();
    for what in [
        "notification",
        "camera",
        "microphone",
        "position",
        "clipboard",
        "midi",
        "fonts",
        "frame-position",
    ] {
        assert!(rig.ran(&format!("{what}-refused")), "{what}: {beacons:?}");
    }
    assert!(!beacons.iter().any(|beacon| beacon.contains("granted")), "{beacons:?}");
    for what in ["camera", "microphone"] {
        assert!(
            rig.ran(&format!("{what}-refused-NotAllowedError")),
            "{what}: {beacons:?}"
        );
    }
    refused("the camera, the microphone or the screen");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn autoplay_is_allowed_and_silent() {
    let rig = Rig::new(|path, _| {
        (path == "/autoplay").then(|| {
            page(
                "const c=document.createElement('canvas');c.width=16;c.height=16;c.getContext('2d').fillRect(0,0,4,4);\
                 const x=new AudioContext();const o=x.createOscillator();const d=x.createMediaStreamDestination();\
                 o.connect(d);o.connect(x.destination);o.start();\
                 const v=document.createElement('video');\
                 v.srcObject=new MediaStream([...c.captureStream(10).getTracks(),...d.stream.getTracks()]);\
                 document.body.append(v);let r;try{await v.play();r='played'}catch(e){r='refused-'+e.name}\
                 await b('autoplay-'+r);await b('sound-'+x.state);await sleep(1000);",
            )
        })
    });
    let _opened = rig.run("/autoplay");
    assert!(rig.ran("autoplay-played"), "{:?}", rig.beacons());
    assert!(rig.ran("sound-running"), "{:?}", rig.beacons());
    // The page plays a tone at full level. The engine was told to have no audio device, and it does
    // not know where the audio server is: nothing of it is connected to one, and none holds a device.
    let helper = rig.host().helper().expect("helper");
    let mut processes = descendants(helper);
    assert!(
        processes
            .iter()
            .any(|(_, line)| line.contains("--disable-audio-output")),
        "no process was told to have no audio device: {processes:?}"
    );
    processes.push((helper, "the helper".to_owned()));
    let mut looked = 0;
    for (pid, line) in &processes {
        // The system hides the files and the environment of the processes in the sandbox, which can
        // open neither.
        let Ok(environment) = std::fs::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        assert!(
            !String::from_utf8_lossy(&environment).contains("XDG_RUNTIME_DIR="),
            "{line}"
        );
        for file in std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let target = std::fs::read_link(file.path()).unwrap_or_default();
            assert!(!target.starts_with("/dev/snd"), "{line} holds {}", target.display());
        }
        looked += 1;
    }
    assert!(
        looked >= 2,
        "only {looked} of {} processes could be read",
        processes.len()
    );
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn screen_capture_is_cancelled() {
    let rig = Rig::new(|path, _| {
        (path == "/screen").then(|| {
            page(
                "const m=navigator.mediaDevices;\
                 await Promise.race([m.getDisplayMedia({video:true}).then(()=>b('screen-granted'),\
                   (e)=>b('screen-refused-'+e.name)),sleep(4000)]);\
                 await Promise.race([m.getUserMedia({video:{mandatory:{chromeMediaSource:'desktop'}}}).then(\
                   ()=>b('desktop-granted'),(e)=>b('desktop-refused-'+e.name)),sleep(4000)]);",
            )
        })
    });
    rig.run("/screen");
    assert!(rig.ran("screen-refused"), "{:?}", rig.beacons());
    assert!(rig.ran("desktop-refused"), "{:?}", rig.beacons());
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn other_programs_are_not_started() {
    // An invented scheme: nothing on this computer answers it.
    let rig = Rig::new(|path, _| {
        (path == "/external").then(|| {
            page(
                "const f=document.createElement('iframe');f.src='moonbase-test-nothing:from-frame';document.body.append(f);\
                 await sleep(500);\
                 const a=document.createElement('a');a.href='moonbase-test-nothing:from-link';document.body.append(a);\
                 a.click();await sleep(1500);await b('after-attempts');",
            )
        })
    });
    let opened = rig.open("/external");
    assert!(
        wait(Duration::from_secs(30), || rig.ran("after-attempts")
            || opened.failure_code().is_some()),
        "{:?}",
        opened.status()
    );
    refused("a navigation of a frame");
    refused("a navigation of the page");
    // Every program the engine started is one of its own.
    for (_, line) in descendants(rig.host().helper().expect("helper")) {
        assert!(
            line.is_empty() || line.contains("moonbase-bridge-browser") && line.contains("--type="),
            "another program runs: {line}"
        );
    }
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn script_dialogs_return_at_once() {
    let rig = Rig::new(|path, _| {
        (path == "/dialogs").then(|| {
            page(
                "alert('x');await b('after-alert');const c=confirm('x');await b('confirm-'+c);\
                 const p=prompt('x');await b('prompt-'+p);print();await b('after-print');\
                 addEventListener('beforeunload',(e)=>{e.preventDefault();e.returnValue='stay'});\
                 setInterval(()=>b('open'),100);",
            )
        })
    });
    let opened = rig.run("/dialogs");
    for beacon in ["after-alert", "confirm-false", "prompt-null", "after-print"] {
        assert!(rig.ran(beacon), "{beacon}: {:?}", rig.beacons());
    }
    refused("a script dialog");
    assert!(opened.is_live());
    // A page that wants to stay is closed all the same.
    drop(opened);
    std::thread::sleep(Duration::from_secs(1));
    let before = rig.site.requests().len();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(rig.site.requests().len(), before, "the page is still there");
}

// ---- logins and certificates

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_login_request_is_cancelled() {
    let rig = Rig::new(|path, _| match path {
        "/login" => Some(page(
            "const r=await fetch('/auth').then((x)=>x.status,()=>0);await b('after-fetch-'+r);\
             const f=document.createElement('iframe');f.src='/auth';document.body.append(f);await sleep(1000);",
        )),
        "/auth" => Some(Reply::of(401, "text/plain", b"no").with("WWW-Authenticate", "Basic realm=\"test\"")),
        _ => None,
    });
    rig.run("/login");
    assert!(rig.ran("after-fetch-"));
    refused("a login");
    assert!(
        rig.site
            .requests()
            .iter()
            .all(|request| !request.head.to_ascii_lowercase().contains("authorization:")),
        "an answer to a login request was sent"
    );
}

/// A site whose certificate nobody signed. It counts the requests that came through.
fn untrusted_site() -> (u16, Arc<AtomicUsize>) {
    let certificate = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("certificate");
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(certificate.signing_key.serialize_der().into());
    #[allow(deprecated, reason = "the provider the rest of Bridge has; this is a test")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate.cert.der().clone()], key)
        .expect("configuration");
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let requests = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (config, count) = (Arc::clone(&config), Arc::clone(&count));
            std::thread::spawn(move || {
                let session = rustls::ServerConnection::new(config).expect("session");
                let mut stream = rustls::StreamOwned::new(session, stream);
                let mut buffer = [0_u8; 4096];
                if stream.read(&mut buffer).is_ok_and(|read| read > 0) {
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                }
            });
        }
    });
    (port, requests)
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_wrong_certificate_is_refused() {
    let (port, requests) = untrusted_site();
    let rig = Rig::new(move |path, _| {
        (path == "/secure").then(|| {
            page(&format!(
                "const r=await fetch('https://localhost:{port}/x').then(()=>'loaded',()=>'refused');await b('secure-'+r);"
            ))
        })
    });
    rig.run("/secure");
    assert!(rig.ran("secure-refused"), "{:?}", rig.beacons());
    let main = rig.open_url(&format!("https://localhost:{port}/"));
    page_fails(&rig, &main);
    assert_eq!(requests.load(Ordering::SeqCst), 0, "a request came through");
    refused("a wrong certificate");
}

// ---- Bridge's own port

/// Every way a page can ask for something, at each spelling of the local computer.
const REACH: &str = "const BP=BRIDGE_PORT;\
const hosts=['127.0.0.1','localhost','LOCALHOST','localhost.','x.localhost','127.1','127.9.9.9','2130706433','0x7f.0.0.1','0.0.0.0','[::1]','[::ffff:127.0.0.1]'];\
const kinds={\
 fetch:(u)=>fetch(u+'fetch',{mode:'no-cors'}),\
 cors:(u)=>fetch(u+'cors'),\
 post:(u)=>fetch(u+'post',{method:'POST',mode:'no-cors',body:'x'}),\
 preflight:(u)=>fetch(u+'preflight',{method:'PUT',headers:{'X-Test':'1'}}),\
 xhr:(u)=>new Promise((r)=>{const x=new XMLHttpRequest();x.open('GET',u+'xhr');x.onloadend=r;x.send()}),\
 img:(u)=>new Promise((r)=>{const i=new Image();i.onload=i.onerror=r;i.src=u+'img'}),\
 script:(u)=>new Promise((r)=>{const e=document.createElement('script');e.onload=e.onerror=r;e.src=u+'script';document.head.append(e)}),\
 css:(u)=>new Promise((r)=>{const e=document.createElement('link');e.rel='stylesheet';e.onload=e.onerror=r;e.href=u+'css';document.head.append(e)}),\
 hints:(u)=>{for(const k of ['preconnect','dns-prefetch','prefetch','preload']){const e=document.createElement('link');e.rel=k;e.as='image';e.href=u+k;document.head.append(e)}},\
 video:(u)=>new Promise((r)=>{const v=document.createElement('video');v.muted=true;v.preload='auto';v.onerror=v.onloadedmetadata=r;v.src=u+'video'}),\
 iframe:(u)=>new Promise((r)=>{const f=document.createElement('iframe');f.onload=r;f.src=u+'iframe';document.body.append(f)}),\
 beacon:(u)=>navigator.sendBeacon(u+'beacon','x'),\
 sse:(u)=>{const e=new EventSource(u+'sse');setTimeout(()=>e.close(),300)},\
 worker:(u)=>{try{new Worker(u+'worker')}catch(e){}},\
 module:(u)=>import(u+'module').catch(()=>0),\
 form:(u)=>new Promise((r)=>{const f=document.createElement('iframe');f.name='sink'+Math.random();document.body.append(f);\
   const m=document.createElement('form');m.method='POST';m.action=u+'form';m.target=f.name;document.body.append(m);m.submit();setTimeout(r,300)}),\
};\
for(const h of hosts){const u='http://'+h+':'+BP+'/leak-';\
 await Promise.all(Object.values(kinds).map((f)=>\
   Promise.race([Promise.resolve().then(()=>f(u)).catch(()=>0),sleep(1500)])))}\
await sleep(500);";

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn bridges_port_cannot_be_reached_by_a_page() {
    let rig = Rig::new(|path, ports| {
        (path == "/reach").then(|| page(&REACH.replace("BRIDGE_PORT", &ports.bridge.to_string())))
    });
    let opened = rig.run("/reach");
    refused("a request to Bridge's own port");
    bridge_untouched(&rig, "a page");
    assert!(opened.is_live(), "{:?}", opened.status());
}

/// Closes a known gap of Windows (ADR-014): there only the `Origin` check of Bridge stops these.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_websocket_cannot_reach_bridges_port() {
    let rig = Rig::new(|path, ports| {
        (path == "/socket").then(|| {
            page(&format!(
                "for(const h of ['127.0.0.1','localhost','LOCALHOST','localhost.','x.localhost','127.1','127.9.9.9',\
                   '2130706433','0x7f.0.0.1','0.0.0.0','[::1]','[::]','[::ffff:127.0.0.1]','[::ffff:0.0.0.0]'])\
                 for(const k of ['ws','wss']){{\
                   const r=await new Promise((d)=>{{try{{const s=new WebSocket(k+'://'+h+':{}/ws');\
                     s.onopen=()=>d('open');s.onerror=()=>d('error')}}catch(e){{d('threw')}}setTimeout(()=>d('silent'),2000)}});\
                   if(r==='open')await b('socket-open-'+h)}}\
                 const s=new WebSocket('ws://127.0.0.1:{}/other');\
                 await new Promise((d)=>{{s.onopen=s.onerror=d}});",
                ports.bridge, ports.site,
            ))
        })
    });
    rig.run("/socket");
    assert!(!rig.ran("socket-open"), "{:?}", rig.beacons());
    bridge_untouched(&rig, "a WebSocket");
    // The same kind of address with another port does arrive: the test can see a WebSocket.
    assert!(rig.site.saw("/other"), "no WebSocket works at all");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_worker_cannot_reach_bridges_port() {
    const TRY: &str = "const u='127.0.0.1:BRIDGE_PORT/worker';\
        const all=()=>Promise.allSettled([fetch('http://'+u,{mode:'no-cors'}),fetch('/redir'),\
          new Promise((d)=>{const s=new WebSocket('ws://'+u);s.onopen=s.onerror=d})]);";
    let rig = Rig::new(|path, ports| {
        let attempt = TRY.replace("BRIDGE_PORT", &ports.bridge.to_string());
        match path {
            "/workers" => Some(page(
                "const w=new Worker('/worker.js');await new Promise((d)=>{w.onmessage=d});await b('worker-ran');\
                 const s=new SharedWorker('/shared.js');await new Promise((d)=>{s.port.onmessage=d});await b('shared-ran');\
                 await navigator.serviceWorker.register('/service.js');\
                 const r=await navigator.serviceWorker.ready;\
                 await new Promise((d)=>{navigator.serviceWorker.onmessage=d;r.active.postMessage(1)});await b('service-ran');",
            )),
            "/worker.js" => Some(Reply::of(
                200,
                "text/javascript",
                format!("{attempt}all().then(()=>postMessage(1))").as_bytes(),
            )),
            "/shared.js" => Some(Reply::of(
                200,
                "text/javascript",
                format!("{attempt}onconnect=(e)=>all().then(()=>e.ports[0].postMessage(1))").as_bytes(),
            )),
            "/service.js" => Some(Reply::of(
                200,
                "text/javascript",
                format!("{attempt}onmessage=(e)=>e.waitUntil(all().then(()=>e.source.postMessage(1)))").as_bytes(),
            )),
            "/redir" => Some(Reply::redirect(&format!("http://127.0.0.1:{}/worker", ports.bridge))),
            _ => None,
        }
    });
    rig.run("/workers");
    for beacon in ["worker-ran", "shared-ran", "service-ran"] {
        assert!(rig.ran(beacon), "{beacon}: {:?}", rig.beacons());
    }
    bridge_untouched(&rig, "a worker");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_redirect_to_bridges_port_is_not_followed() {
    let rig = Rig::new(|path, ports| match path {
        "/redirects" => Some(page(
            "const r='/redir';\
             const f=document.createElement('iframe');f.src=r;document.body.append(f);\
             const i=new Image();i.src=r;\
             const s=document.createElement('script');s.src=r;document.head.append(s);\
             const c=document.createElement('link');c.rel='stylesheet';c.href=r;document.head.append(c);\
             await fetch(r,{mode:'no-cors'}).catch(()=>0);await fetch(r).catch(()=>0);\
             await new Promise((d)=>{const x=new XMLHttpRequest();x.open('GET',r);x.onloadend=d;x.send()});\
             await sleep(1500);",
        )),
        "/redir" => Some(Reply::redirect(&format!(
            "http://127.0.0.1:{}/redirected",
            ports.bridge
        ))),
        _ => None,
    });
    rig.run("/redirects");
    assert!(rig.site.saw("/redir"), "the redirect was never asked for");
    bridge_untouched(&rig, "a redirect");
}

/// The limit of the rule: a foreign name that leads to this computer is not in the engine's list. Such a
/// request arrives with that name as its host, and Bridge answers every foreign host with 403 (test
/// `a_foreign_host_name_is_refused` of bridge-server).
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_foreign_name_for_this_computer_keeps_its_name() {
    let timing = Timing {
        switches: "map-name=rebound.example",
        ..Timing::default()
    };
    let rig = Rig::with_timing(timing, |path, ports| {
        (path == "/rebound").then(|| {
            page(&format!(
                "await fetch('http://rebound.example:{}/rebound',{{mode:'no-cors'}}).catch(()=>0);await sleep(300);",
                ports.bridge
            ))
        })
    });
    rig.run("/rebound");
    let requests = rig.bridge.requests_for("/rebound");
    assert!(!requests.is_empty(), "the name led nowhere, so this test shows nothing");
    let host = format!("Host: rebound.example:{}", rig.bridge.port);
    for request in requests {
        assert!(request.head.contains(&host), "{}", request.head);
    }
}

// ---- developer tools, private mode, the sandbox, reports, logs

/// The ports that processes listen on: the inode of the socket and the line of the table.
fn listening() -> Vec<(String, String)> {
    ["tcp", "tcp6"]
        .iter()
        .flat_map(|table| {
            let table = std::fs::read_to_string(format!("/proc/net/{table}")).unwrap_or_default();
            table
                .lines()
                .skip(1)
                .filter_map(|line| {
                    let fields: Vec<&str> = line.split_whitespace().collect();
                    (fields.get(3) == Some(&"0A")).then(|| (fields[9].to_owned(), line.to_owned()))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn the_engine_opens_no_port_and_knows_no_desktop() {
    let rig = Rig::new(|path, _| (path == "/stay").then(|| page("await b('tools-'+(typeof chrome));")));
    let opened = rig.run("/stay");
    assert!(opened.is_live());
    let helper = rig.host().helper().expect("helper");
    let ports = listening();
    let mut processes = descendants(helper);
    processes.push((helper, "the helper".to_owned()));
    assert!(processes.len() >= 4, "{processes:?}");
    for (pid, line) in &processes {
        // Developer tools would listen for a debugger.
        for entry in std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let target = std::fs::read_link(entry.path()).unwrap_or_default();
            let target = target.to_string_lossy().into_owned();
            let open = ports.iter().find(|(inode, _)| target == format!("socket:[{inode}]"));
            assert!(open.is_none(), "{line} listens: {open:?}");
        }
        assert!(!line.contains("remote-debugging"), "{line}");
        let environment = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        for entry in environment.split(|byte| *byte == 0) {
            let entry = String::from_utf8_lossy(entry);
            assert!(
                !entry.starts_with("DISPLAY=") && !entry.starts_with("WAYLAND_") && !entry.starts_with("XDG_RUNTIME"),
                "{line} has {entry}"
            );
        }
    }
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn the_engine_runs_in_its_sandbox() {
    let rig = Rig::new(|path, _| (path == "/stay").then(|| page("")));
    let _opened = rig.run("/stay");
    let own = std::fs::read_link("/proc/self/ns/user").expect("namespace");
    let pages = renderers(&rig);
    assert!(!pages.is_empty());
    for pid in pages {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("status");
        let value = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .map(str::trim)
                .map(str::to_owned)
        };
        assert_eq!(value("Seccomp:").as_deref(), Some("2"), "no filter for system calls");
        assert_eq!(value("NoNewPrivs:").as_deref(), Some("1"));
        assert!(
            value("NSpid:").is_some_and(|numbers| numbers.split_whitespace().count() > 1),
            "the process sees the others: {status}"
        );
        // The link of another user namespace may be refused to us, which says the same.
        let namespace = std::fs::read_link(format!("/proc/{pid}/ns/user"));
        assert!(!namespace.is_ok_and(|namespace| namespace == own));
    }
    for (_, line) in descendants(rig.host().helper().expect("helper")) {
        assert!(!line.contains("--no-sandbox"), "{line}");
    }
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn nothing_is_kept_between_runs() {
    let mut rig = Rig::new(|path, _| match path {
        "/set" => Some(page(
            "document.cookie='mb-cookie=mb-kept;max-age=3600;path=/';localStorage.setItem('mb-item','mb-kept');\
             await sleep(500);",
        )),
        // Another document, so what it finds was kept somewhere.
        "/same" | "/next" => Some(page(&format!(
            "const n='{}-';await b(n+'cookie-'+document.cookie.includes('mb-cookie=mb-kept'));\
             await b(n+'storage-'+(localStorage.getItem('mb-item')==='mb-kept'));",
            path.trim_start_matches('/')
        ))),
        _ => None,
    });
    rig.run("/set");
    rig.run("/same");
    assert!(
        rig.ran("same-cookie-true") && rig.ran("same-storage-true"),
        "the engine keeps nothing even while it runs, so this test shows nothing: {:?}",
        rig.beacons()
    );
    rig.restart(|folder| {
        std::fs::create_dir_all(folder.join("old").join("deeper")).expect("dirs");
        std::fs::write(folder.join("old").join("deeper").join("kept.txt"), "x").expect("file");
        std::fs::write(folder.join("left-over.txt"), "x").expect("file");
        assert!(
            !holds(folder, b"mb-cookie") && !holds(folder, b"mb-item") && !holds(folder, b"127.0.0.1"),
            "a page left something"
        );
    });
    rig.run("/next");
    assert!(rig.ran("next-cookie-false"), "a cookie came back");
    assert!(rig.ran("next-storage-false"), "local storage came back");
    assert!(
        !rig.folder.join("left-over.txt").exists() && !rig.folder.join("old").exists(),
        "what an earlier run left is still there"
    );
}

/// Whether a file under `folder` holds `text`.
fn holds(folder: &Path, text: &[u8]) -> bool {
    std::fs::read_dir(folder).into_iter().flatten().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return holds(&path, text);
        }
        std::fs::read(&path).is_ok_and(|bytes| bytes.windows(text.len()).any(|part| part == text))
    })
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_foreign_data_folder_is_refused() {
    let mut rig = Rig::new(|path, _| (path == "/stay").then(|| page("")));
    rig.restart(|folder| {
        let _ = std::fs::remove_dir_all(folder);
        std::fs::create_dir_all(folder).expect("dir");
        std::fs::write(folder.join("precious.txt"), "x").expect("file");
    });
    let opened = rig.open("/stay");
    page_fails(&rig, &opened);
    assert!(rig.folder.join("precious.txt").exists());
    assert_eq!(rig.host().helper(), None, "the engine runs without its folder");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_crash_writes_and_sends_no_report() {
    let rig = Rig::new(|path, _| (path == "/stay").then(|| page("")));
    let opened = rig.run("/stay");
    let helper = rig.host().helper().expect("helper");
    let reporter = |line: &str| line.contains("crashpad") || line.contains("crash-handler");
    let below = descendants(helper);
    assert!(!below.iter().any(|(_, line)| reporter(line)), "{below:?}");
    // The processes of pages ignore this signal; a fault of their own ends them all the same.
    signal(helper, Signal::SEGV);
    assert!(wait(Duration::from_secs(10), || opened.failure_code().is_some()));
    std::thread::sleep(Duration::from_millis(500));
    for (pid, line) in &below {
        assert!(!runs(*pid), "{line} is left");
    }
    let mut folders = vec![rig.folder.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            assert!(
                path.extension().is_none_or(|extension| extension != "dmp"),
                "{}",
                path.display()
            );
            if path.is_dir() {
                folders.push(path);
            }
        }
    }
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn the_log_holds_no_address() {
    let rig = Rig::new(|path, ports: Ports| {
        path.starts_with("/overlay").then(|| {
            page(&format!(
                "console.error(location.href);window.open('/popup-SECRET');\
                 fetch('http://127.0.0.1:{}/SECRET').catch(()=>0);\
                 const f=document.createElement('iframe');f.src='moonbase-test-nothing:SECRET';document.body.append(f);\
                 setTimeout(()=>{{throw new Error('SECRET')}},10);await sleep(500);",
                ports.bridge
            ))
        })
    });
    let opened = rig.run("/overlay?token=SECRET#SECRET");
    assert!(opened.is_live());
    // An address that does not load, and one that is refused.
    let missing = rig.open("/missing?token=SECRET");
    page_fails(&rig, &missing);
    let log = log();
    assert!(log.contains("http://127.0.0.1") && log.contains("was refused"), "{log}");
    assert!(!log.contains("SECRET"), "{log}");
    for (_, line) in descendants(rig.host().helper().expect("helper")) {
        assert!(!line.contains("SECRET"), "{line}");
    }
}

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::audio::{AudioHub, build_streaming_wav_header};
use crate::state::{FrameHub, ShareStore};
use crate::win_util;

pub struct StreamServerHandle {
    pub port: u16,
    stop_flag: Arc<AtomicBool>,
}

impl StreamServerHandle {
    pub fn start(
        port: u16,
        store: Arc<Mutex<ShareStore>>,
        hub: Arc<FrameHub>,
        audio_hub: Arc<AudioHub>,
    ) -> Result<Self, String> {
        let addr = format!("0.0.0.0:{}", port);
        let listener = TcpListener::bind(&addr).map_err(|e| format!("Port {}: {}", port, e))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Nonblocking error: {}", e))?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&stop_flag);

        thread::spawn(move || {
            while !flag_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, peer)) => {
                        let st = Arc::clone(&store);
                        let hb = Arc::clone(&hub);
                        let ah = Arc::clone(&audio_hub);
                        let fl = Arc::clone(&flag_clone);
                        thread::spawn(move || {
                            handle_client(stream, peer, st, hb, ah, fl);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(45));
                    }
                    Err(_) => {
                        thread::sleep(Duration::from_millis(120));
                    }
                }
            }
        });

        Ok(Self { port, stop_flag })
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
    }
}

impl Drop for StreamServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_client(
    mut stream: TcpStream,
    peer: SocketAddr,
    store: Arc<Mutex<ShareStore>>,
    hub: Arc<FrameHub>,
    audio_hub: Arc<AudioHub>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_nodelay(true);

    let mut req_buf = [0u8; 4096];
    let n = match stream.read(&mut req_buf) {
        Ok(0) | Err(_) => return,
        Ok(n) => n,
    };

    let req_str = String::from_utf8_lossy(&req_buf[..n]);
    let mut lines = req_str.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    if method != "GET" && method != "HEAD" {
        write_response(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain",
            b"Method Not Allowed",
            None,
        );
        return;
    }

    let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));
    let query_pin = parse_query_param(query, "pin");
    let query_mode = parse_query_param(query, "mode");
    let cookie_pin = extract_cookie_pin(lines);
    let peer_ip = peer.ip().to_string();

    let (blocked, pin_required, expected_pin, host_name) = match store.lock() {
        Ok(g) => (
            g.is_ip_blocked(&peer_ip),
            g.settings.pin_enabled && !g.settings.pin_code.trim().is_empty(),
            g.settings.pin_code.trim().to_string(),
            g.host_name.clone(),
        ),
        Err(_) => return,
    };

    if blocked {
        match path {
            "/" | "/index.html" | "/tv" | "/tv.html" => {
                let html = build_blocked_html(&host_name);
                write_response(
                    &mut stream,
                    "403 Forbidden",
                    "text/html; charset=utf-8",
                    html.as_bytes(),
                    None,
                );
            }
            _ => {
                write_response(&mut stream, "403 Forbidden", "text/plain", b"Blocked by host", None);
            }
        }
        return;
    }

    let mut set_cookie: Option<String> = None;
    let authorized = if !pin_required {
        true
    } else if query_pin.as_deref() == Some(expected_pin.as_str()) {
        set_cookie = Some(format!("lss_pin={}; Path=/; SameSite=Lax", expected_pin));
        true
    } else {
        cookie_pin.as_deref() == Some(expected_pin.as_str())
    };

    if !authorized {
        match path {
            "/" | "/index.html" | "/tv" | "/tv.html" => {
                let wrong = query_pin.is_some();
                let html = build_pin_gate_html(path, &host_name, wrong);
                write_response(
                    &mut stream,
                    "200 OK",
                    "text/html; charset=utf-8",
                    html.as_bytes(),
                    None,
                );
            }
            _ => {
                write_response(&mut stream, "401 Unauthorized", "text/plain", b"PIN required", None);
            }
        }
        return;
    }

    match path {
        "/" | "/index.html" => {
            let html = MODERN_VIEWER_HTML.replace("__HOST__", &html_escape(&host_name));
            write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
                set_cookie.as_deref(),
            );
        }
        "/tv" | "/tv.html" => {
            let html = LEGACY_TV_HTML.replace("__HOST__", &html_escape(&host_name));
            write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
                set_cookie.as_deref(),
            );
        }
        "/api/status" => {
            let (audio_rate, audio_ch, audio_active) = audio_hub.format();
            let body = if let Ok(g) = store.lock() {
                json!({
                    "host": g.host_name,
                    "streaming": g.streaming,
                    "paused": g.paused,
                    "blanked": g.blanked,
                    "width": g.out_width,
                    "height": g.out_height,
                    "fps": g.actual_fps,
                    "engine": g.capture_engine,
                    "audioEnabled": g.settings.share_audio && audio_active,
                    "audioSampleRate": audio_rate,
                    "audioChannels": audio_ch,
                    "viewers": g.viewers.len()
                })
                .to_string()
            } else {
                String::from("{}")
            };
            write_response(
                &mut stream,
                "200 OK",
                "application/json",
                body.as_bytes(),
                set_cookie.as_deref(),
            );
        }
        "/frame.jpg" => {
            let (_, jpeg, _, _, _) = hub.latest_frame();
            write_response(
                &mut stream,
                "200 OK",
                "image/jpeg",
                &jpeg,
                set_cookie.as_deref(),
            );
        }
        "/audio.pcm" => {
            stream_audio(&mut stream, &peer_ip, &store, &audio_hub, &stop_flag, false);
        }
        "/audio.wav" => {
            stream_audio(&mut stream, &peer_ip, &store, &audio_hub, &stop_flag, true);
        }
        "/stream" => {
            let mode_lbl = if query_mode.as_deref() == Some("tv") {
                "TV"
            } else {
                "Web"
            };
            let reg = store.lock().ok().map(|mut g| {
                let (id, kicked, should_notify) = g.register_viewer(peer_ip.clone(), mode_lbl);
                (id, kicked, should_notify, g.hwnd, g.lang.clone())
            });
            let Some((viewer_id, kicked, should_notify, hwnd, lang)) = reg else {
                return;
            };

            if should_notify {
                let (title, body) = if lang == "pl" {
                    ("Nowy widz połączony", format!("{} ({})", peer_ip, mode_lbl))
                } else {
                    ("New viewer connected", format!("{} ({})", peer_ip, mode_lbl))
                };
                win_util::send_windows_notification(hwnd, title, &body);
            }

            stream_mjpeg(&mut stream, &hub, &stop_flag, &kicked, set_cookie.as_deref());

            if let Ok(mut g) = store.lock() {
                g.unregister_viewer(viewer_id);
            }
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found", None);
        }
    }
}

fn stream_mjpeg(
    stream: &mut TcpStream,
    hub: &Arc<FrameHub>,
    stop_flag: &Arc<AtomicBool>,
    kicked: &Arc<AtomicBool>,
    set_cookie: Option<&str>,
) {
    let mut header = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\nCache-Control: no-store, no-cache, must-revalidate, max-age=0\r\nPragma: no-cache\r\nConnection: close\r\n",
    );
    if let Some(c) = set_cookie {
        header.push_str(&format!("Set-Cookie: {}\r\n", c));
    }
    header.push_str("\r\n");

    if stream.write_all(header.as_bytes()).is_err() {
        return;
    }

    let mut last_seq = 0u64;
    let (init_seq, init_jpeg, _, _, active) = hub.latest_frame();
    if active && !init_jpeg.is_empty() {
        if write_mjpeg_part(stream, &init_jpeg).is_err() {
            return;
        }
        last_seq = init_seq;
    }

    while !stop_flag.load(Ordering::Relaxed) && !kicked.load(Ordering::Relaxed) {
        let Some((seq, jpeg)) = hub.wait_next_frame(last_seq, Duration::from_millis(500)) else {
            break;
        };
        if kicked.load(Ordering::Relaxed) || stop_flag.load(Ordering::Relaxed) {
            break;
        }
        last_seq = seq;
        if write_mjpeg_part(stream, &jpeg).is_err() {
            break;
        }
    }
}

fn stream_audio(
    stream: &mut TcpStream,
    peer_ip: &str,
    store: &Arc<Mutex<ShareStore>>,
    audio_hub: &Arc<AudioHub>,
    stop_flag: &Arc<AtomicBool>,
    as_wav: bool,
) {
    let want_audio = store
        .lock()
        .map(|g| g.streaming && g.settings.share_audio)
        .unwrap_or(false);
    let (rate, channels, active) = audio_hub.format();
    if !want_audio || !active {
        write_response(
            stream,
            "503 Service Unavailable",
            "text/plain",
            b"Audio sharing disabled",
            None,
        );
        return;
    }

    let ctype = if as_wav {
        "audio/wav"
    } else {
        "application/octet-stream"
    };
    let hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nX-Audio-Rate: {}\r\nX-Audio-Channels: {}\r\nCache-Control: no-store, no-cache\r\nConnection: close\r\n\r\n",
        ctype, rate, channels
    );
    if stream.write_all(hdr.as_bytes()).is_err() {
        return;
    }
    if as_wav {
        let wav_hdr = build_streaming_wav_header(rate, channels);
        if stream.write_all(&wav_hdr).is_err() {
            return;
        }
    }
    let _ = stream.flush();

    let mut last_seq = audio_hub.current_seq();
    while !stop_flag.load(Ordering::Relaxed) {
        let blocked = store
            .lock()
            .map(|g| g.is_ip_blocked(peer_ip) || !g.settings.share_audio || !g.streaming)
            .unwrap_or(true);
        if blocked {
            break;
        }
        let Some((seq, pcm)) = audio_hub.wait_next_chunk(last_seq, Duration::from_millis(600)) else {
            break;
        };
        last_seq = seq;
        if stream.write_all(&pcm).is_err() || stream.flush().is_err() {
            break;
        }
    }
}

fn write_mjpeg_part(stream: &mut TcpStream, jpeg: &[u8]) -> std::io::Result<()> {
    let part_hdr = format!(
        "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        jpeg.len()
    );
    stream.write_all(part_hdr.as_bytes())?;
    stream.write_all(jpeg)?;
    stream.write_all(b"\r\n")?;
    stream.flush()
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    set_cookie: Option<&str>,
) {
    let mut hdr = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        status,
        content_type,
        body.len()
    );
    if let Some(c) = set_cookie {
        hdr.push_str(&format!("Set-Cookie: {}\r\n", c));
    }
    hdr.push_str("\r\n");
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn parse_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn extract_cookie_pin<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("cookie") {
                for item in v.split(';') {
                    if let Some((ck, cv)) = item.trim().split_once('=') {
                        if ck.trim() == "lss_pin" {
                            return Some(cv.trim().to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn build_blocked_html(host: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"UTF-8\"/><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"/><title>LAN Screen Share</title><style>body{{margin:0;background:#0b0e14;color:#eef2f8;font-family:Arial,sans-serif;text-align:center;padding-top:18vh}}.box{{display:inline-block;background:#161b24;border:1px solid #ef4444;border-radius:14px;padding:28px 32px;width:340px;max-width:88vw}}h2{{margin:0 0 10px;color:#fca5a5;font-size:19px}}p{{margin:0;color:#8e9aae;font-size:13.5px;line-height:1.5}}</style></head><body><div class=\"box\"><h2>{}</h2><p>Polaczenie zostalo rozlaczone przez gospodarza.<br/>Disconnected by host.</p></div></body></html>",
        html_escape(host)
    )
}

fn build_pin_gate_html(path: &str, host: &str, wrong: bool) -> String {
    let err_html = if wrong {
        "<div style=\"color:#fca5a5;font-size:13px;margin-bottom:12px\">Nieprawidlowy PIN / Invalid PIN</div>"
    } else {
        ""
    };
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"UTF-8\"/><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"/><title>LAN Screen Share — PIN</title><style>body{{margin:0;background:#0b0e14;color:#eef2f8;font-family:Arial,sans-serif;text-align:center;padding-top:14vh}}.box{{display:inline-block;background:#161b24;border:1px solid #2c3342;border-radius:14px;padding:28px 32px;width:300px;max-width:88vw}}h2{{margin:0 0 8px;font-size:19px}}p{{margin:0 0 18px;color:#8e9aae;font-size:13px}}input{{width:100%;box-sizing:border-box;padding:12px;border-radius:9px;border:1px solid #2c3342;background:#0b0e14;color:#eef2f8;font-size:20px;text-align:center;letter-spacing:6px;margin-bottom:14px}}button{{width:100%;padding:12px;border:none;border-radius:9px;background:#0ea5e9;color:#fff;font-size:15px;font-weight:700;cursor:pointer}}</style></head><body><div class=\"box\"><h2>{}</h2><p>Wpisz PIN / Enter PIN</p>{}<form method=\"GET\" action=\"{}\"><input name=\"pin\" type=\"password\" inputmode=\"numeric\" maxlength=\"8\" autofocus required/><button type=\"submit\">Polacz / Connect</button></form></div></body></html>",
        html_escape(host),
        err_html,
        html_escape(path)
    )
}

const MODERN_VIEWER_HTML: &str = r##"<!DOCTYPE html>
<html lang="pl">
<head>
<meta charset="UTF-8"/>
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1"/>
<title>__HOST__ — LAN Screen Share</title>
<style>
:root{--bg:#06080d;--bar:rgba(15,18,24,.88);--border:#273145;--text:#eef2f8;--muted:#8e9aae;--accent:#38bdf8;--green:#10b981;--red:#ef4444}
*{box-sizing:border-box;margin:0;padding:0}
html,body{width:100%;height:100%;background:var(--bg);color:var(--text);font-family:"Segoe UI",system-ui,sans-serif;overflow:hidden}
.stage{width:100%;height:100%;display:flex;align-items:center;justify-content:center;position:relative}
#feed{max-width:100%;max-height:100%;width:100%;height:100%;object-fit:contain;display:block;background:#000}
#feed.fill{object-fit:cover}
.hud{position:fixed;left:50%;bottom:18px;transform:translateX(-50%);background:var(--bar);border:1px solid var(--border);backdrop-filter:blur(10px);border-radius:999px;padding:7px 14px;display:flex;align-items:center;gap:8px;transition:opacity .25s;z-index:20;max-width:96vw;flex-wrap:wrap;justify-content:center}
.hud.idle{opacity:0;pointer-events:none}
.dot{width:8px;height:8px;border-radius:50%;background:var(--green);box-shadow:0 0 8px var(--green)}
.host{font-weight:700;font-size:13px;white-space:nowrap}
.meta{font-size:11.5px;color:var(--muted);font-family:Consolas,monospace;white-space:nowrap}
.btn{height:30px;padding:0 11px;border-radius:999px;border:1px solid var(--border);background:#161b24;color:var(--text);font-size:12px;font-weight:600;cursor:pointer;text-decoration:none;display:inline-flex;align-items:center;gap:5px}
.btn:hover{border-color:var(--accent);color:var(--accent)}
.btn.active{border-color:var(--green);color:var(--green);background:rgba(16,185,129,.14)}
.btn.hidden{display:none}
.overlay{position:fixed;inset:0;background:rgba(6,8,13,.92);display:none;align-items:center;justify-content:center;z-index:50;text-align:center;padding:24px}
.overlay.show{display:flex}
.ov-box{background:#161b24;border:1px solid var(--red);border-radius:14px;padding:26px 30px;max-width:360px}
.ov-box h2{font-size:18px;color:#fca5a5;margin-bottom:8px}
.ov-box p{font-size:13px;color:var(--muted);line-height:1.5}
@media(max-width:680px){.meta{display:none}}
</style>
</head>
<body>
<div class="stage">
  <img id="feed" src="/stream" alt="LAN Stream"/>
</div>
<div class="overlay" id="blocked-ov">
  <div class="ov-box">
    <h2>__HOST__</h2>
    <p>Polaczenie zostalo rozlaczone przez gospodarza.<br/>Disconnected by host.</p>
  </div>
</div>
<div class="hud" id="hud">
  <i class="dot"></i>
  <span class="host">__HOST__</span>
  <span class="meta" id="meta">LIVE</span>
  <button class="btn" id="btn-audio" type="button">Audio: OFF</button>
  <button class="btn" id="btn-fit" type="button">Fit / Fill</button>
  <button class="btn" id="btn-fs" type="button">Fullscreen</button>
  <a class="btn" href="/frame.jpg" download="screen-snapshot.jpg">Snapshot</a>
  <a class="btn" href="/tv">TV Mode</a>
</div>
<script>
const feed=document.getElementById('feed'),hud=document.getElementById('hud'),meta=document.getElementById('meta');
const btnAudio=document.getElementById('btn-audio'),blockedOv=document.getElementById('blocked-ov');
let hideTimer=null,blocked=false,audioOn=false,audioCtrl=null,audioCtx=null;
function bump(){hud.classList.remove('idle');clearTimeout(hideTimer);hideTimer=setTimeout(()=>hud.classList.add('idle'),3500);}
document.addEventListener('mousemove',bump);
document.addEventListener('touchstart',bump);
bump();
document.getElementById('btn-fit').onclick=()=>feed.classList.toggle('fill');
document.getElementById('btn-fs').onclick=()=>{if(!document.fullscreenElement)document.documentElement.requestFullscreen().catch(()=>{});else document.exitFullscreen().catch(()=>{});};
function stopAudio(){
  audioOn=false;
  btnAudio.classList.remove('active');
  btnAudio.textContent='Audio: OFF';
  if(audioCtrl){try{audioCtrl.abort();}catch(e){} audioCtrl=null;}
  if(audioCtx){try{audioCtx.close();}catch(e){} audioCtx=null;}
}
async function startAudio(){
  stopAudio();
  audioOn=true;
  btnAudio.classList.add('active');
  btnAudio.textContent='Audio: ON';
  const AC=window.AudioContext||window.webkitAudioContext;
  if(!AC){stopAudio();return;}
  audioCtx=new AC();
  await audioCtx.resume();
  audioCtrl=new AbortController();
  try{
    const resp=await fetch('/audio.pcm',{signal:audioCtrl.signal});
    if(!resp.ok||!resp.body){stopAudio();return;}
    const rate=parseInt(resp.headers.get('X-Audio-Rate')||'48000',10)||48000;
    const ch=parseInt(resp.headers.get('X-Audio-Channels')||'2',10)||2;
    const frameBytes=ch*2;
    const reader=resp.body.getReader();
    let carry=new Uint8Array(0);
    let playAt=audioCtx.currentTime+0.06;
    while(audioOn){
      const {value,done}=await reader.read();
      if(done||!value)break;
      const merged=new Uint8Array(carry.length+value.length);
      merged.set(carry,0);
      merged.set(value,carry.length);
      const validBytes=merged.length-(merged.length%frameBytes);
      carry=merged.slice(validBytes);
      const frames=validBytes/frameBytes;
      if(frames<=0)continue;
      const buf=audioCtx.createBuffer(ch,frames,rate);
      const dv=new DataView(merged.buffer,merged.byteOffset,validBytes);
      const left=buf.getChannelData(0);
      const right=ch>1?buf.getChannelData(1):null;
      for(let i=0;i<frames;i++){
        const off=i*frameBytes;
        left[i]=dv.getInt16(off,true)/32768;
        if(right)right[i]=dv.getInt16(off+2,true)/32768;
      }
      const src=audioCtx.createBufferSource();
      src.buffer=buf;
      src.connect(audioCtx.destination);
      const now=audioCtx.currentTime;
      if(playAt<now+0.01||playAt>now+0.35)playAt=now+0.05;
      src.start(playAt);
      playAt+=buf.duration;
    }
  }catch(e){}
  if(audioOn)stopAudio();
}
btnAudio.onclick=()=>{if(audioOn)stopAudio();else startAudio();};
feed.onerror=()=>{
  if(blocked)return;
  setTimeout(()=>{if(!blocked)feed.src='/stream?r='+Date.now();},1800);
};
async function pollStatus(){
  try{
    const resp=await fetch('/api/status');
    if(resp.status===403){
      blocked=true;
      stopAudio();
      feed.src='';
      blockedOv.classList.add('show');
      return;
    }
    const s=await resp.json();
    btnAudio.classList.toggle('hidden',!s.audioEnabled);
    if(!s.audioEnabled&&audioOn)stopAudio();
    meta.textContent=(s.width||0)+'x'+(s.height||0)+' • '+Math.round(s.fps||0)+' FPS'+(s.engine?' • '+s.engine:'')+(s.paused?' • PAUSED':'');
  }catch(e){}
}
pollStatus();setInterval(pollStatus,2500);
</script>
</body>
</html>"##;

const LEGACY_TV_HTML: &str = r##"<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8"/>
<meta name="viewport" content="width=device-width,initial-scale=1"/>
<title>__HOST__ — TV Mode</title>
<style>
html,body{margin:0;padding:0;width:100%;height:100%;background:#000;color:#fff;font-family:Arial,sans-serif;overflow:hidden;text-align:center}
#wrap{position:relative;width:100%;height:100%}
#screen{width:100%;height:100%;object-fit:contain;background:#000;display:block}
#bar{position:absolute;bottom:14px;left:50%;margin-left:-175px;width:350px;background:rgba(15,18,24,0.82);padding:8px;border-radius:8px;border:1px solid #334155}
.tvbtn{padding:8px 12px;margin:0 4px;background:#0ea5e9;color:#fff;border:none;border-radius:6px;font-size:14px;font-weight:bold;cursor:pointer}
.tvbtn.alt{background:#334155}
</style>
</head>
<body>
<div id="wrap">
  <img id="screen" src="/stream?mode=tv" alt="TV Stream"/>
  <div id="bar">
    <button class="tvbtn" id="btn-mode" type="button">Tryb Polling (Stary TV)</button>
    <button class="tvbtn alt" id="btn-hide" type="button">Ukryj pasek</button>
  </div>
</div>
<script>
var img=document.getElementById('screen');
var bar=document.getElementById('bar');
var btnMode=document.getElementById('btn-mode');
var btnHide=document.getElementById('btn-hide');
var polling=false;
var timer=null;
function nextFrame(){
  if(!polling)return;
  var loader=new Image();
  loader.onload=function(){img.src=loader.src;if(polling)timer=setTimeout(nextFrame,120);};
  loader.onerror=function(){if(polling)timer=setTimeout(nextFrame,900);};
  loader.src='/frame.jpg?t='+(new Date().getTime());
}
btnMode.onclick=function(){
  polling=!polling;
  if(timer){clearTimeout(timer);timer=null;}
  if(polling){btnMode.innerHTML='Tryb MJPEG (Szybki)';nextFrame();}
  else{btnMode.innerHTML='Tryb Polling (Stary TV)';img.src='/stream?mode=tv&r='+(new Date().getTime());}
};
btnHide.onclick=function(){bar.style.display='none';};
img.onclick=function(){bar.style.display='block';};
setTimeout(function(){bar.style.display='none';},6000);
</script>
</body>
</html>"##;

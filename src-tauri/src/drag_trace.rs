use super::*;
use serde_json::{json,Value};
use std::sync::OnceLock;

static ENABLED: OnceLock<bool> = OnceLock::new();
static TRACE: Mutex<Option<(u64,Instant,Vec<Value>)>>=Mutex::new(None);

#[tauri::command]
pub fn trace_enabled(app:AppHandle)->bool {
    *ENABLED.get_or_init(|| std::fs::remove_file(shared(&app).data_dir.join("drag-debug.once")).is_ok())
}

pub fn active()->bool {
    TRACE.lock().unwrap().as_ref().is_some_and(|(_,t,v)|t.elapsed().as_secs()<15 && v.len()<4000)
}

pub fn record(mut entry:Value) {
    let mut trace=TRACE.lock().unwrap();
    if let Some((_,start,rows))=trace.as_mut() {
        if rows.len()<4010 {
            entry["ms"]=json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis());
            entry["us"]=json!(start.elapsed().as_micros());
            rows.push(entry);
        }
    }
}

pub fn bounds(w:&WebviewWindow,event:&str) {
    if !active(){return}
    record(json!({"event":event,"origin":w.inner_position().ok(),"size":w.inner_size().ok(),"dpi":window_factor(w),"margins":*MARGINS.lock().unwrap()}));
}

pub fn start(app:&AppHandle,w:&WebviewWindow,id:u64,grab:(f64,f64),displays:&[Monitor]) {
    if id>6 || !trace_enabled(app.clone()){return}
    *TRACE.lock().unwrap()=Some((id,Instant::now(),Vec::new()));
    let screens:Vec<_>=displays.iter().map(|m|{
        let a=area_of(m);
        json!({"work":[a.x,a.y,a.w,a.h],"dpi":m.scale_factor(),"size":m.size()})
    }).collect();
    record(json!({"event":"start","id":id,"grab":grab,"screens":screens}));
    bounds(w,"before");
    let handle=app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        flush(&handle,Some(id));
    });
}

fn flush(app:&AppHandle,expected:Option<u64>) {
    let mut trace=TRACE.lock().unwrap();
    if expected.is_some() && trace.as_ref().map(|v|v.0)!=expected {return}
    if let Some((id,_,rows))=trace.take() {
        let path=shared(app).data_dir.join(format!("drag-{id}-native.json"));
        std::thread::spawn(move || {
            if let Ok(data)=serde_json::to_vec(&rows) {let _=std::fs::write(path,data);}
        });
    }
}
pub fn finish(app:&AppHandle){flush(app,None)}

#[tauri::command]
pub fn trace_layout(app:AppHandle,id:u64,rows:Vec<Value>) {
    if !(1..=6).contains(&id) || rows.len()>4010 || !trace_enabled(app.clone()){return}
    let path=shared(&app).data_dir.join(format!("drag-{id}-layout.json"));
    std::thread::spawn(move || {
        if let Ok(data)=serde_json::to_vec(&rows) {let _=std::fs::write(path,data);}
    });
}

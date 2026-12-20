//! デバイスの一覧を表示し、指定した入力元を2秒録音して音量を表示する（動作確認用）。
//! cargo run -p koe-audio --example devices -- [mic|loopback] [デバイス ID]
fn main() {
    let list = koe_audio::list_devices().expect("一覧");
    println!("バックエンド: {}", list.backend);
    for (label, devs) in [("マイク", &list.mic), ("ループバック", &list.loopback)] {
        println!("{label}:");
        for d in devs {
            println!(
                "  {}{} [{}]",
                if d.is_default { "* " } else { "  " },
                d.name,
                d.id
            );
        }
    }
    let Some(src) = std::env::args().nth(1) else {
        return;
    };
    let source: koe_audio::Source = src.parse().expect("source");
    let dev = std::env::args().nth(2);
    let total = std::sync::Arc::new(std::sync::Mutex::new((0usize, 0f32)));
    let t2 = total.clone();
    let cap = koe_audio::start(source, dev.as_deref(), move |ev| match ev {
        koe_audio::CaptureEvent::Samples(s) => {
            let mut t = t2.lock().unwrap();
            t.0 += s.len();
            t.1 = s.iter().fold(t.1, |a, b| a.max(b.abs()));
        }
        koe_audio::CaptureEvent::Error(e) => eprintln!("エラー: {e}"),
    })
    .expect("録音");
    println!(
        "{}（{}Hz）を2秒録音します",
        cap.device_name(),
        cap.sample_rate()
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    cap.stop();
    let t = total.lock().unwrap();
    println!("サンプル数 {}、最大振幅 {:.4}", t.0, t.1);
}

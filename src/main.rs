//! linux-legion — центр управления ноутбуками Lenovo Legion в Linux:
//! режимы питания, лимиты мощности, вентиляторы, подсветка Spectrum, батарея.
//!
//! `linux_legion`              — работа с ноутбуком;
//! `linux_legion --simulate`   — демо-режим без железа;
//! `linux_legion --page N`     — открыть раздел N (0 главная … 4 устройство);
//! `linux_legion --screenshot F` — снимок окна в PNG без показа окна;
//!   `--scale 1.33`, `--size 1360x1000`, `--scroll-to lighting-layers`, серия кадров —
//!   `--frames 60 --interval 80` и `{n}` в имени файла (номер кадра);
//! `LEGION_LANG=en`             — язык интерфейса (главнее выбора в шапке);
//! `linux_legion --apply`      — применить сохранённые значения режима «Свой»;
//! `linux_legion --daemon`     — служба автоприменения (см. `autoapply`);
//! `linux_legion --hidden`     — запуск в трей без окна;
//! `LEGION_TRACE=1`            — печатать пакеты подсветки в stderr.

#[macro_use]
extern crate syngui;

mod autoapply;
mod hw;
mod i18n;
mod settings;
mod spectrum;
mod ui;
mod worker;

use syngui::prelude::*;
use syngui::text::icon_fonts::material;
use ui::app::{build_root, AppCtx};

const STYLES: &str = include_str!("../styles/app.mss");
const ICON: &[u8] = include_bytes!("../assets/icon/linux-legion-256.png");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--gpu-uv") {
        match hw::nvidia::run_cli(&args[pos + 1..]) {
            Ok(done) => {
                if !done.is_empty() {
                    println!("{}", done.join(", "));
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "--gpu-powerd") {
        match hw::nvidia::run_powerd_cli(&args[pos + 1..]) {
            Ok(done) => {
                if !done.is_empty() {
                    println!("{}", done.join(", "));
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let simulate = args.iter().any(|a| a == "--simulate");
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if simulate {
        let root = hw::sim::install();
        hw::nvidia::set_simulated(true);
        autoapply::set_dir(root.join("config"));
    }
    i18n::init();
    if args.iter().any(|a| a == "--daemon") {
        autoapply::daemon();
    }
    if args.iter().any(|a| a == "--apply") {
        match autoapply::apply() {
            Ok(done) if done.is_empty() => println!("{}", t!("нечего применять (режим не «Свой» или значения уже стоят)")),
            Ok(done) => println!("{}", t!("применено: {list}", list = done.join(", "))),
            Err(e) => {
                eprintln!("{}", t!("ошибка: {e}", e = e));
                std::process::exit(1);
            }
        }
        return;
    }
    // Сигналы создаются один раз, до run().
    let ctx = AppCtx::new(simulate);
    if let Some(n) = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)?.parse().ok()) {
        ctx.go(n);
    }
    if let Some(out) = arg("--screenshot") {
        let num = |name: &str, default: f64| arg(name).and_then(|v| v.parse().ok()).unwrap_or(default);
        let scale = num("--scale", 1.0);
        let size = arg("--size")
            .and_then(|s| {
                let (w, h) = s.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .unwrap_or((1360, 900));
        // Прокрутка к именованному участку: запрос — когда страница уже разложена.
        let scroll_to = arg("--scroll-to");
        let calls = std::cell::Cell::new(0u32);
        let ready = move || {
            calls.set(calls.get() + 1);
            if calls.get() == 4 {
                if let Some(name) = &scroll_to {
                    syngui::widgets::scroll_to_named(name.clone());
                }
            }
            calls.get() >= 8
        };
        let opts = syngui::shot::ShotOptions {
            wait: std::time::Duration::from_millis(2500),
            ready: Some(Box::new(ready)),
            frames: num("--frames", 1.0) as u32,
            interval: std::time::Duration::from_millis(num("--interval", 100.0) as u64),
            ..Default::default()
        };
        let build = move || -> Box<dyn Widget> {
            ctx.start();
            Box::new(build_root(ctx.clone()))
        };
        if let Err(e) = syngui::shot::render_png_with(build, STYLES, size, scale, &out, opts) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    // Трей есть всегда; закрытие окна прячет его туда, если включено в левой панели.
    syngui::app::set_hide_on_close(settings::tray());
    let tray = syngui::app::TrayConfig::new()
        .icon_png(ICON.to_vec())
        .tooltip("Legion Control")
        .menu_show(t!("Показать окно"))
        .menu_separator()
        .menu_exit(t!("Выход"))
        .close_action(syngui::app::TrayCloseAction::Exit);

    App::new()
        .title("Legion Control")
        .app_id("linux-legion")
        .with_window_icon_png(ICON)
        .with_tray(tray)
        .with_single_instance("linux-legion")
        .size(1360, 900)
        .min_size(1180, 720)
        .with_icon_font(material::FONT_DATA)
        .with_styles_str(STYLES)
        .start_hidden(args.iter().any(|a| a == "--hidden"))
        .run(move |_| {
            ctx.start();
            // Смена языка (выбор в шапке) — перестроить всё окно.
            let ctx = ctx.clone();
            Box::new(ui::widgets::reactive(move || {
                syngui::i18n::subscribe();
                build_root(ctx.clone())
            }))
        });
}

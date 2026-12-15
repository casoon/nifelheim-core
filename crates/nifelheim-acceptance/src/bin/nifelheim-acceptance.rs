use std::process::ExitCode;

use nifelheim_acceptance::{export, offline};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("offline-check") => offline::self_test().map(|()| println!("Netzwerksperre wirkt")),
        Some("import") => export::cli_path()
            .and_then(|cli| nifelheim_acceptance::import::run(&cli))
            .map(|()| println!("Import und Quellvergleich ohne Netz: OK, Verfälschung erkannt")),
        Some("video") => export::cli_path()
            .and_then(|cli| nifelheim_acceptance::video::run(&cli))
            .map(|()| {
                println!(
                    "Video (ohne Netz, Mock-Engine): MP4 mit Ton- und Untertitelspur, Dauer stimmt"
                )
            }),
        Some("export") => {
            let model = args.get(1).map_or("voxcpm2-8bit", String::as_str);
            export::cli_path()
                .and_then(|cli| export::run(&cli, model))
                .and_then(|lines| {
                    let mut failed = false;
                    for l in &lines {
                        let verdict = if l.problems.is_empty() {
                            "OK".into()
                        } else {
                            l.problems.join("; ")
                        };
                        println!(
                            "{}: Datei {:.3} s, Job {:.3} s  {verdict}",
                            l.format, l.file_s, l.job_s
                        );
                        failed |= !l.problems.is_empty();
                    }
                    if failed {
                        Err(nifelheim_acceptance::Error::Command("Abweichungen".into()))
                    } else {
                        Ok(())
                    }
                })
        }
        _ => {
            eprintln!(
                "Nutzung: nifelheim-acceptance offline-check | import | video | export [modell-id]"
            );
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("FEHLER: {e}");
            ExitCode::FAILURE
        }
    }
}

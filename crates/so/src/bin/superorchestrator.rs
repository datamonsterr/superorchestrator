use std::io::IsTerminal;
use std::process::ExitCode;

fn main() -> ExitCode {
    if std::io::stderr().is_terminal() {
        eprintln!(
            "warning: 'superorchestrator' is deprecated and will be removed in the next release; use 'so'"
        );
    }
    so::run()
}

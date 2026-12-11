#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ctx = match kite_cli::Ctx::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("kite: {e}");
            std::process::exit(1);
        }
    };
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let code = kite_cli::run(&args, &ctx, &mut out, &mut err).await;
    std::process::exit(code);
}

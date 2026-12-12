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
    if let Ok(kite_cli::Command::Mcp { profile }) = kite_cli::parse(&args) {
        let opts = kite_cli::mcp::McpOptions::default();
        let code = kite_cli::mcp::serve(std::sync::Arc::new(ctx), profile, opts, tokio::io::stdin(), tokio::io::stdout()).await;
        std::process::exit(code);
    }
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let code = kite_cli::run(&args, &ctx, &mut out, &mut err).await;
    std::process::exit(code);
}

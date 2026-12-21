use sandwalker::{Browser, Result};
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let url = args.get(1).map(String::as_str).unwrap_or("data:text/html,<title>Hello Arrakis</title><h1 id=h>Spice</h1>");
    let out = args.get(2).map(String::as_str).unwrap_or("shot.png");
    let exe = std::env::var("CHROME").unwrap_or_else(|_| "google-chrome".into());
    let mut b = Browser::launch(&exe)?;
    let mut p = b.new_page()?;
    p.goto(url)?;
    println!("title: {}", p.title()?);
    if p.locator("h1").count()? > 0 { println!("h1: {}", p.locator("h1").inner_text()?); }
    p.screenshot(out)?;
    println!("saved {out}");
    Ok(())
}

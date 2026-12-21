//! `#[sandwalker::test]`: write a browser test as a plain function that receives a page.
//!
//! ```ignore
//! #[sandwalker::test]
//! fn opens_the_gate(page: &Page) -> sandwalker::Result<()> {
//!     page.goto("https://example.com")?;
//!     page.locator("h1").expect_text("Example")
//! }
//!
//! #[sandwalker::test]
//! async fn async_flavour(page: Page) -> sandwalker::Result<()> {
//!     page.goto("https://example.com").await?;
//!     page.locator("h1").expect_text("Example").await
//! }
//! ```
//! The argument's name is yours; its type is filled in for you (`&sandwalker::Page`, or an owned
//! `sandwalker::asynch::Page` for `async fn`). Each test gets its own isolated context in a shared
//! Chrome. On failure the runner writes a trace (screenshot, DOM, steps, console, network).
use proc_macro::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, parse_macro_input};

#[proc_macro_attribute]
pub fn test(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let f = parse_macro_input!(item as ItemFn);
    let (attrs, vis, name, body) = (&f.attrs, &f.vis, &f.sig.ident, &f.block);
    let arg = match f.sig.inputs.first() {
        Some(FnArg::Typed(t)) => match &*t.pat {
            Pat::Ident(i) => i.ident.clone(),
            _ => return syn::Error::new_spanned(&t.pat, "name the page argument, e.g. `page`").to_compile_error().into(),
        },
        _ => return syn::Error::new_spanned(&f.sig, "a sandwalker test takes one argument: the page").to_compile_error().into(),
    };
    let label = name.to_string();
    let out = if f.sig.asyncness.is_some() {
        quote! {
            #(#attrs)*
            #[test]
            #vis fn #name() {
                ::sandwalker::runner::run_async(
                    concat!(module_path!(), "::", #label),
                    |#arg: ::sandwalker::asynch::Page| ::sandwalker::runner::typed(async move #body),
                )
            }
        }
    } else {
        quote! {
            #(#attrs)*
            #[test]
            #vis fn #name() {
                ::sandwalker::runner::run(
                    concat!(module_path!(), "::", #label),
                    |#arg: &::sandwalker::Page| -> ::sandwalker::Result<()> #body,
                )
            }
        }
    };
    out.into()
}

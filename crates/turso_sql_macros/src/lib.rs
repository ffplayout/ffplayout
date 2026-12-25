use std::{env, fs, path::PathBuf};

use proc_macro::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, LitStr, parse_macro_input};

/// Derive `FromRow` for structs with named fields.
///
/// Supports `#[turso_sql(default)]` (missing/invalid column falls back to
/// `Default`) and `#[turso_sql(skip)]` (field is never read from the row).
#[proc_macro_derive(FromRow, attributes(turso_sql))]
pub fn derive_from_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let Data::Struct(data) = &input.data else {
        return syn::Error::new_spanned(&input, "FromRow supports only structs")
            .to_compile_error()
            .into();
    };
    let Fields::Named(fields) = &data.fields else {
        return syn::Error::new_spanned(&input, "FromRow requires named fields")
            .to_compile_error()
            .into();
    };

    let mut inits = Vec::new();
    for field in &fields.named {
        let ident = field.ident.as_ref().expect("named field");
        let column = ident.to_string();
        let mut default = false;
        let mut skip = false;

        for attr in &field.attrs {
            if attr.path().is_ident("turso_sql") {
                let parsed = attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("default") {
                        default = true;
                    } else if meta.path.is_ident("skip") {
                        skip = true;
                    } else {
                        return Err(meta.error("unsupported turso_sql attribute"));
                    }
                    Ok(())
                });
                if let Err(err) = parsed {
                    return err.to_compile_error().into();
                }
            }
        }

        inits.push(if skip {
            quote! { #ident: ::core::default::Default::default() }
        } else if default {
            quote! { #ident: ::turso_sql::Row::try_get(row, #column).unwrap_or_default() }
        } else {
            quote! { #ident: ::turso_sql::Row::try_get(row, #column)? }
        });
    }

    quote! {
        impl #impl_generics ::turso_sql::FromRow<'_, ::turso_sql::sqlite::SqliteRow>
            for #name #ty_generics #where_clause
        {
            fn from_row(row: &::turso_sql::sqlite::SqliteRow) -> ::turso_sql::Result<Self> {
                Ok(Self { #(#inits),* })
            }
        }
    }
    .into()
}

/// Embed all `<version>_<description>.sql` files of a directory (relative to
/// the calling crate's manifest directory) into a `Migrator`.
#[proc_macro]
pub fn migrate(input: TokenStream) -> TokenStream {
    let path = parse_macro_input!(input as LitStr).value();
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set");
    let dir = PathBuf::from(manifest).join(path);

    let mut entries = Vec::new();
    let read = match fs::read_dir(&dir) {
        Ok(read) => read,
        Err(err) => {
            let msg = format!("cannot read migrations {}: {err}", dir.display());
            return quote! { compile_error!(#msg) }.into();
        }
    };

    for entry in read.flatten() {
        let file = entry.path();
        if file.extension().is_none_or(|ext| ext != "sql") {
            continue;
        }
        let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
        let Some((version, description)) = stem.split_once('_') else {
            continue;
        };
        let Ok(version) = version.parse::<i64>() else {
            continue;
        };
        let description = description.replace('_', " ");
        let abs = fs::canonicalize(&file).unwrap_or(file).to_string_lossy().into_owned();
        entries.push((version, description, abs));
    }
    entries.sort_by_key(|entry| entry.0);

    let items = entries.iter().map(|(version, description, abs)| {
        quote! { ::turso_sql::migrate::Migration::new(#version, #description, include_str!(#abs)) }
    });

    quote! { ::turso_sql::migrate::Migrator::new(vec![#(#items),*]) }.into()
}

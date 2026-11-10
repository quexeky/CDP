//! Derive macros for CDP payload and message definitions.
//!
//! Two derives describe a message:
//!
//! - [`CdpValue`] generates the fixed-width payload encoding for a struct or enum.
//! - [`CdpMessage`] attaches the protocol identity: a payload-type ID and a role.
//!
//! Both expect the application-facing `cdp` crate to be in scope, because that
//! is where CDP's traits live.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{parse_macro_input, Data, DeriveInput, Fields, Generics, LitInt, Result, Type, Variant};

/// Derives [`cdp::__private::CdpValue`] for a struct or enum.
///
/// Fields are encoded in declaration order with no padding. Enum variants must
/// carry an explicit `#[cdp(tag = N)]` so their wire tags do not move when
/// variants are reordered.
#[proc_macro_derive(CdpValue, attributes(cdp))]
pub fn derive_value(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_value(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Derives [`cdp::CdpMessage`] from `#[cdp(id = ..., kind = ...)]` attributes.
///
/// `kind` is one of `state`, `event`, or `command`.
#[proc_macro_derive(CdpMessage, attributes(cdp))]
pub fn derive_message(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_message(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Emits the `CdpValue` implementation for a struct or enum.
fn expand_value(input: &DeriveInput) -> Result<TokenStream2> {
    let name = &input.ident;
    let generics = bounded_generics(&input.generics);
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let (size, encode, decode) = match &input.data {
        Data::Struct(data) => expand_struct_fields(&data.fields),
        Data::Enum(data) => expand_enum_variants(&data.variants)?,
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "CdpValue cannot be derived for unions",
            ))
        }
    };

    Ok(quote! {
        impl #impl_generics ::cdp::__private::CdpValue for #name #ty_generics #where_clause {
            const ENCODED_SIZE: usize = #size;

            fn encode(
                &self,
                writer: &mut ::cdp::__private::Writer<'_>,
            ) -> ::core::result::Result<(), ::cdp::__private::CodecError> {
                #encode
                Ok(())
            }

            fn decode(
                reader: &mut ::cdp::__private::Reader<'_>,
            ) -> ::core::result::Result<Self, ::cdp::__private::CodecError> {
                #decode
            }
        }
    })
}

/// Size, encoding, and decoding for a struct's fields, in declaration order.
fn expand_struct_fields(fields: &Fields) -> (TokenStream2, TokenStream2, TokenStream2) {
    let members: Vec<_> = fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            field
                .ident
                .clone()
                .map_or_else(|| syn::Member::Unnamed(index.into()), syn::Member::Named)
        })
        .collect();
    let types: Vec<&Type> = fields.iter().map(|field| &field.ty).collect();

    let size = encoded_size_of(&types);
    let encode = quote! {
        #(::cdp::__private::CdpValue::encode(&self.#members, writer)?;)*
    };
    let decode = if fields.is_empty() {
        // Preserve the exact spelling: unit structs need `Self`, empty braced
        // structs need `Self {}`, and empty tuple structs need `Self()`.
        match fields {
            Fields::Unit => quote!(Ok(Self)),
            Fields::Named(_) => quote!(Ok(Self {})),
            Fields::Unnamed(_) => quote!(Ok(Self())),
        }
    } else {
        match fields {
            Fields::Named(_) => quote! {
                Ok(Self {
                    #(#members: ::cdp::__private::CdpValue::decode(reader)?,)*
                })
            },
            Fields::Unnamed(_) => quote! {
                Ok(Self(#(<#types as ::cdp::__private::CdpValue>::decode(reader)?),*))
            },
            Fields::Unit => unreachable!("handled above"),
        }
    };

    (size, encode, decode)
}

/// Size, encoding, and decoding for an enum, keyed by explicit variant tags.
fn expand_enum_variants(
    variants: &syn::punctuated::Punctuated<Variant, syn::token::Comma>,
) -> Result<(TokenStream2, TokenStream2, TokenStream2)> {
    let mut variant_sizes = Vec::new();
    let mut encode_arms = Vec::new();
    let mut decode_arms = Vec::new();

    for (index, variant) in variants.iter().enumerate() {
        let ident = &variant.ident;
        let tag = variant_tag(variant, index)?;
        let fields = &variant.fields;
        let types: Vec<&Type> = fields.iter().map(|field| &field.ty).collect();
        variant_sizes.push(encoded_size_of(&types));

        // Bindings are named `field_0`, `field_1`, ... so encode arms are uniform.
        let bindings: Vec<_> = (0..fields.len())
            .map(|index| syn::Ident::new(&format!("field_{index}"), ident.span()))
            .collect();
        let binding_refs: Vec<_> = bindings.iter().map(|binding| quote!(&#binding)).collect();

        match fields {
            Fields::Unit => {
                encode_arms.push(quote! {
                    Self::#ident => {
                        ::cdp::__private::CdpValue::encode(&#tag, writer)?;
                    }
                });
                decode_arms.push(quote!(#tag => Ok(Self::#ident)));
            }
            Fields::Unnamed(_) => {
                encode_arms.push(quote! {
                    Self::#ident(#(#bindings),*) => {
                        ::cdp::__private::CdpValue::encode(&#tag, writer)?;
                        #(::cdp::__private::CdpValue::encode(#binding_refs, writer)?;)*
                    }
                });
                decode_arms.push(quote! {
                    #tag => Ok(Self::#ident(
                        #(<#types as ::cdp::__private::CdpValue>::decode(reader)?),*
                    ))
                });
            }
            Fields::Named(_) => {
                let names: Vec<_> = fields
                    .iter()
                    .map(|field| field.ident.clone().expect("named field"))
                    .collect();
                let name_refs: Vec<_> = names.iter().map(|name| quote!(&#name)).collect();
                encode_arms.push(quote! {
                    Self::#ident { #(#bindings),* } => {
                        ::cdp::__private::CdpValue::encode(&#tag, writer)?;
                        #(::cdp::__private::CdpValue::encode(#name_refs, writer)?;)*
                    }
                });
                decode_arms.push(quote! {
                    #tag => Ok(Self::#ident {
                        #(#names: ::cdp::__private::CdpValue::decode(reader)?,)*
                    })
                });
            }
        }
    }

    let size = {
        let sizes = variant_sizes.iter().map(|size| size);
        quote!(2 + ::cdp::__private::max_encoded_size(&[#(#sizes),*]))
    };
    let encode = quote! {
        match self {
            #(#encode_arms)*
        }
    };
    let decode = quote! {
        match <u16 as ::cdp::__private::CdpValue>::decode(reader)? {
            #(#decode_arms,)*
            _ => return Err(::cdp::__private::CodecError::InvalidValue),
        }
    };

    Ok((size, encode, decode))
}

/// Reads a variant's required `#[cdp(tag = N)]`.
fn variant_tag(variant: &Variant, index: usize) -> Result<u16> {
    let mut tag = None;
    for attribute in &variant.attrs {
        if !attribute.path().is_ident("cdp") {
            continue;
        }
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("tag") {
                let value: LitInt = meta.value()?.parse()?;
                tag = Some(value.base10_parse()?);
                Ok(())
            } else {
                Err(meta.error("unsupported cdp variant attribute"))
            }
        })?;
    }
    tag.ok_or_else(|| {
        syn::Error::new_spanned(
            &variant.ident,
            format!(
                "enum variant `{}` (position {index}) needs an explicit `#[cdp(tag = N)]` \
                 so its wire tag stays stable",
                variant.ident
            ),
        )
    })
}

/// Sums the encoded sizes of `types` as a const expression.
fn encoded_size_of(types: &[&Type]) -> TokenStream2 {
    let sizes = types
        .iter()
        .map(|ty| quote!(<#ty as ::cdp::__private::CdpValue>::ENCODED_SIZE));
    quote!(0 #(+ #sizes)*)
}

/// Emits the `CdpMessage` implementation from `#[cdp(id = ..., kind = ...)]`.
fn expand_message(input: &DeriveInput) -> Result<TokenStream2> {
    let name = &input.ident;
    let generics = bounded_generics(&input.generics);
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let mut id = None;
    let mut kind = None;
    for attribute in &input.attrs {
        if !attribute.path().is_ident("cdp") {
            continue;
        }
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("id") {
                let value: LitInt = meta.value()?.parse()?;
                id = Some(value.base10_parse::<u16>()?);
                Ok(())
            } else if meta.path.is_ident("kind") {
                let value = meta.value()?;
                let ident: syn::Ident = value.parse()?;
                kind = Some(ident);
                Ok(())
            } else {
                Err(meta.error("unsupported cdp message attribute"))
            }
        })?;
    }

    let id =
        id.ok_or_else(|| syn::Error::new_spanned(name, "CdpMessage needs `#[cdp(id = ...)]`"))?;
    let kind =
        kind.ok_or_else(|| syn::Error::new_spanned(name, "CdpMessage needs `#[cdp(kind = ...)]`"))?;
    let kind = match kind.to_string().as_str() {
        "state" => quote!(::cdp::MessageKind::State),
        "event" => quote!(::cdp::MessageKind::Event),
        "command" => quote!(::cdp::MessageKind::Command),
        other => {
            return Err(syn::Error::new_spanned(
                name,
                format!("`{other}` is not a message kind; use state, event, or command"),
            ))
        }
    };

    Ok(quote! {
        impl #impl_generics ::cdp::CdpMessage for #name #ty_generics #where_clause {
            const ID: u16 = #id;
            const KIND: ::cdp::MessageKind = #kind;
        }
    })
}

/// Clones `generics` with a `CdpValue` bound on every type parameter, so derived
/// impls work for generic structs and enums.
fn bounded_generics(generics: &Generics) -> Generics {
    let mut bounded = generics.clone();
    for parameter in bounded.params.iter_mut() {
        if let syn::GenericParam::Type(type_param) = parameter {
            type_param
                .bounds
                .push(syn::parse_quote!(::cdp::__private::CdpValue));
        }
    }
    bounded
}

//! Component and port code generation.
//!
//! Generated code here refers to the runtime crate by absolute path
//! (`::aluda_runtime::...`), so a crate expanding a model with ports or
//! components must depend on `aluda-runtime`. Models without them expand to
//! code with no runtime dependency.
//!
//! # Port messages
//! Every message or struct named as a `message_type` in the model's `ports`
//! list gets an `impl ::aluda_runtime::PortMessage`: fields are written in
//! declaration order as fixed-width little-endian bytes (`bool` as one byte,
//! 0 or 1), with a `WIRE_SIZE` constant. Encoding and decoding use only
//! checked slice access and return `SerializationError` instead of
//! panicking. Field types must be primitive numbers or `bool`, and
//! `WIRE_SIZE` must not exceed `::aluda_runtime::port::MAX_MESSAGE_SIZE`.
//!
//! # Components
//! For a component `Foo` the generator emits:
//! - `FooConfig`: an empty `ComponentConfig` (the model has no component
//!   configuration fields yet).
//! - `FooState`: a `ComponentState` holding `current`, the component's state
//!   value, or no fields if the component declares no state.
//! - `FooCommand`: an enum with one variant per command (PascalCase), plus
//!   `COUNT` and `ALL`.
//! - `FooPorts<..>`: one field per port, each generic parameter bounded by
//!   `InputPort<M>` or `OutputPort<M>` for the port's message type `M`.
//! - `Foo<..>`: holds config, state and ports. `with_ports(config, ports)`
//!   builds it in the initial state; `ports()` lends the ports; constants
//!   describe port names, directions and message types.
//! - `impl ::aluda_runtime::Component for Foo<..>`, `NAME` the component name
//!   and `ID` its 1-based position in the model. `Component::new` takes no
//!   ports, so it is implemented when every port type is `Default`
//!   (a disconnected handle) and builds `FooPorts::default()`.
//! - If the component names a `state_machine`, `handle(self, event, hooks)`
//!   runs that machine's `step` on the current state and returns the
//!   updated component with the outcome; on a hook error the component is
//!   returned unchanged alongside the error.
//!
//! The initial state is the state machine's `INITIAL_STATE` if one is
//! linked, otherwise the first variant of the state enum. Construction does
//! not run the initial state's `on_enter` action; hooks run only from
//! `handle`.
//!
//! # Traceability
//! - REQ-GEN-011: Generates structs, traits and implementations for components
//! - REQ-CMP-001: Components have associated Config, State and Ports types
//! - REQ-CMP-002: Components have static NAME and ID identifiers
//! - REQ-CMP-003: Component construction returns `Result<Self, InitError>`
//! - REQ-PRT-001: Port messages implement serialize/deserialize
//! - REQ-PRT-010: Input ports parameterized by message type
//! - REQ-PRT-020: Output ports parameterized by message type

use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};

use super::naming::{pascal_ident, snake_ident};
use super::{first_duplicate, traces_doc};
use crate::model::{Component, Field, Model, PortDef};

/// Maximum serialized size the runtime accepts for one message.
///
/// Mirrors `aluda_runtime::port::MAX_MESSAGE_SIZE`; the codegen crate cannot
/// depend on the runtime crate, so the value is restated here.
const MAX_MESSAGE_SIZE: usize = 256;

/// Port direction parsed from the model's `direction` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// Receives messages.
    Input,
    /// Sends messages.
    Output,
}

impl Direction {
    /// Parses a model direction string.
    fn parse(port: &PortDef) -> Result<Self, String> {
        match port.direction.as_str() {
            "input" => Ok(Self::Input),
            "output" => Ok(Self::Output),
            other => Err(format!(
                "Port '{}' direction '{}' must be 'input' or 'output'",
                port.name, other
            )),
        }
    }
}

/// Wire encoding of a primitive field type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WireType {
    /// Fixed-width number written with `to_le_bytes`; holds the byte width.
    Number(usize),
    /// One byte, 0 or 1.
    Bool,
}

impl WireType {
    /// Maps a model field type to its wire encoding.
    fn of(field_type: &str) -> Option<Self> {
        match field_type {
            "u8" | "i8" => Some(Self::Number(1)),
            "u16" | "i16" => Some(Self::Number(2)),
            "u32" | "i32" | "f32" => Some(Self::Number(4)),
            "u64" | "i64" | "f64" => Some(Self::Number(8)),
            "bool" => Some(Self::Bool),
            _ => None,
        }
    }

    /// Encoded width in bytes.
    fn width(self) -> usize {
        match self {
            Self::Number(n) => n,
            Self::Bool => 1,
        }
    }
}

/// Finds the fields of a message or struct type defined in the model.
fn message_fields<'a>(model: &'a Model, type_name: &str) -> Option<&'a [Field]> {
    model
        .messages
        .iter()
        .find(|m| m.name == type_name)
        .map(|m| m.fields.as_slice())
        .or_else(|| {
            model
                .types
                .structs
                .iter()
                .find(|s| s.name == type_name)
                .map(|s| s.fields.as_slice())
        })
}

/// Generates the `PortMessage` implementation for one message type.
fn generate_port_message(model: &Model, type_name: &str) -> Result<TokenStream, String> {
    let fields = message_fields(model, type_name).ok_or_else(|| {
        format!(
            "Port message type '{}' is not a model message or struct",
            type_name
        )
    })?;
    let wire = fields
        .iter()
        .map(|f| {
            WireType::of(&f.field_type).map(|w| (f, w)).ok_or_else(|| {
                format!(
                    "Port message '{}' field '{}' has type '{}'; only integer, float and bool fields can be sent on a port",
                    type_name, f.name, f.field_type
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let offsets: Vec<usize> = wire
        .iter()
        .scan(0usize, |offset, (_, w)| {
            let start = *offset;
            *offset += w.width();
            Some(start)
        })
        .collect();
    let size: usize = wire.iter().map(|(_, w)| w.width()).sum();
    if size > MAX_MESSAGE_SIZE {
        return Err(format!(
            "Port message '{}' is {} bytes; the maximum is {}",
            type_name, size, MAX_MESSAGE_SIZE
        ));
    }

    let name = format_ident!("{}", type_name);
    let writes = wire.iter().zip(&offsets).map(|((f, w), &start)| {
        let field = format_ident!("{}", f.name);
        let end = start + w.width();
        let bytes = match w {
            WireType::Number(_) => quote! { self.#field.to_le_bytes() },
            WireType::Bool => quote! { [u8::from(self.#field)] },
        };
        quote! {
            buffer
                .get_mut(#start..#end)
                .ok_or(::aluda_runtime::SerializationError::BufferTooSmall)?
                .copy_from_slice(&#bytes);
        }
    });
    let reads = wire.iter().zip(&offsets).map(|((f, w), &start)| {
        let field = format_ident!("{}", f.name);
        match w {
            WireType::Number(width) => {
                let ty = format_ident!("{}", f.field_type);
                let end = start + width;
                quote! {
                    #field: #ty::from_le_bytes(
                        buffer
                            .get(#start..#end)
                            .and_then(|bytes| <[u8; #width]>::try_from(bytes).ok())
                            .ok_or(::aluda_runtime::SerializationError::InvalidFormat)?,
                    )
                }
            }
            WireType::Bool => quote! {
                #field: match buffer.get(#start) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(::aluda_runtime::SerializationError::InvalidFormat),
                }
            },
        }
    });

    Ok(quote! {
        impl #name {
            /// Serialized size in bytes.
            pub const WIRE_SIZE: usize = #size;
        }

        impl ::aluda_runtime::PortMessage for #name {
            fn serialize(&self, buffer: &mut [u8]) -> Result<usize, ::aluda_runtime::SerializationError> {
                #(#writes)*
                Ok(#size)
            }

            fn deserialize(buffer: &[u8]) -> Result<Self, ::aluda_runtime::SerializationError> {
                Ok(Self {
                    #(#reads),*
                })
            }

            fn max_size() -> usize {
                #size
            }
        }
    })
}

/// Generates `PortMessage` implementations for every type used by a port.
///
/// # Errors
/// Returns an error if a port's direction is invalid, its name is not
/// snake_case, its message type is not a model message or struct, a field
/// type cannot be encoded, or the encoded size exceeds the runtime maximum.
pub fn generate_port_messages(model: &Model) -> Result<TokenStream, String> {
    model.ports.iter().try_for_each(|p| {
        snake_ident(&p.name, "port")?;
        Direction::parse(p).map(|_| ())
    })?;
    if let Some(dup) = first_duplicate(&model.ports, |a, b| a.name == b.name) {
        return Err(format!("Port '{}' is defined twice", dup.name));
    }
    let types: Vec<&str> =
        model
            .ports
            .iter()
            .map(|p| p.message_type.as_str())
            .fold(Vec::new(), |acc, t| {
                if acc.contains(&t) {
                    acc
                } else {
                    acc.into_iter().chain(core::iter::once(t)).collect()
                }
            });
    let impls = types
        .iter()
        .map(|t| generate_port_message(model, t))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(quote! { #(#impls)* })
}

/// A component port resolved against the model's port list.
struct ResolvedPort<'a> {
    /// Port definition.
    def: &'a PortDef,
    /// Parsed direction.
    direction: Direction,
    /// Field name in the ports struct.
    field: Ident,
    /// Generic parameter naming the port implementation type.
    generic: Ident,
}

/// Resolves the port names a component lists in one direction.
fn resolve_ports<'a>(
    model: &'a Model,
    comp: &Component,
    names: &[String],
    expected: Direction,
) -> Result<Vec<ResolvedPort<'a>>, String> {
    names
        .iter()
        .map(|n| {
            let def =
                model.ports.iter().find(|p| &p.name == n).ok_or_else(|| {
                    format!("Component '{}' uses undefined port '{}'", comp.name, n)
                })?;
            let direction = Direction::parse(def)?;
            if direction != expected {
                return Err(format!(
                    "Component '{}' lists port '{}' as {:?} but it is declared {}",
                    comp.name, n, expected, def.direction
                ));
            }
            Ok(ResolvedPort {
                def,
                direction,
                field: snake_ident(n, "port")?,
                generic: format_ident!("{}Port", pascal_ident(n, "port")?),
            })
        })
        .collect()
}

/// How a component's state is initialised and evolved.
enum StateBinding {
    /// No state declared.
    Stateless,
    /// A state enum with no linked machine; starts at the first variant.
    Fixed { ty: Ident, initial: Ident },
    /// Driven by a generated state machine module.
    Machine {
        ty: Ident,
        event: Ident,
        module: Ident,
    },
}

/// Determines a component's state binding from its `state` and `state_machine`.
fn bind_state(model: &Model, comp: &Component) -> Result<StateBinding, String> {
    match (&comp.state, &comp.state_machine) {
        (_, Some(fsm_name)) => {
            let fsm = model
                .state_machines
                .iter()
                .find(|f| &f.name == fsm_name)
                .ok_or_else(|| {
                    format!(
                        "Component '{}' links undefined state machine '{}'",
                        comp.name, fsm_name
                    )
                })?;
            match &comp.state {
                Some(s) if s != &fsm.state_type => Err(format!(
                    "Component '{}' state '{}' differs from state machine '{}' state type '{}'",
                    comp.name, s, fsm.name, fsm.state_type
                )),
                _ => Ok(StateBinding::Machine {
                    ty: format_ident!("{}", fsm.state_type),
                    event: format_ident!("{}", fsm.events),
                    module: format_ident!("{}", fsm.name),
                }),
            }
        }
        (Some(s), None) => {
            let first = model
                .types
                .enums
                .iter()
                .find(|e| &e.name == s)
                .and_then(|e| e.variants.first())
                .ok_or_else(|| {
                    format!(
                        "Component '{}' state '{}' must be a model enum when no state machine is linked",
                        comp.name, s
                    )
                })?;
            Ok(StateBinding::Fixed {
                ty: format_ident!("{}", s),
                initial: format_ident!("{}", first),
            })
        }
        (None, None) => Ok(StateBinding::Stateless),
    }
}

/// Generates code for one component.
fn generate_component(
    model: &Model,
    comp: &Component,
    index: usize,
) -> Result<TokenStream, String> {
    let id = u16::try_from(index + 1).map_err(|_| {
        format!(
            "Component '{}': too many components for a u16 ID",
            comp.name
        )
    })?;
    let inputs = resolve_ports(model, comp, &comp.input_ports, Direction::Input)?;
    let outputs = resolve_ports(model, comp, &comp.output_ports, Direction::Output)?;
    let ports: Vec<ResolvedPort> = inputs.into_iter().chain(outputs).collect();
    if let Some(dup) = first_duplicate(&ports, |a, b| a.def.name == b.def.name) {
        return Err(format!(
            "Component '{}' lists port '{}' twice",
            comp.name, dup.def.name
        ));
    }
    let binding = bind_state(model, comp)?;
    let commands = comp
        .commands
        .iter()
        .map(|c| pascal_ident(c, "command"))
        .collect::<Result<Vec<_>, _>>()?;
    let named_commands: Vec<(&String, &Ident)> = comp.commands.iter().zip(&commands).collect();
    if let Some((dup, _)) = first_duplicate(&named_commands, |a, b| a.1 == b.1) {
        return Err(format!(
            "Component '{}' command '{}' is duplicated",
            comp.name, dup
        ));
    }

    let name = format_ident!("{}", comp.name);
    let name_str = comp.name.as_str();
    let config = format_ident!("{}Config", comp.name);
    let state = format_ident!("{}State", comp.name);
    let command = format_ident!("{}Command", comp.name);
    let ports_ty = format_ident!("{}Ports", comp.name);
    let traces = traces_doc(&comp.traces);
    let trace_ids: Vec<&str> = comp.traces.iter().map(String::as_str).collect();
    let trace_count = trace_ids.len();
    let is_active = comp.kind == "active";

    let generics: Vec<&Ident> = ports.iter().map(|p| &p.generic).collect();
    let fields: Vec<&Ident> = ports.iter().map(|p| &p.field).collect();
    let bounds: Vec<TokenStream> = ports
        .iter()
        .map(|p| {
            let g = &p.generic;
            let msg = format_ident!("{}", p.def.message_type);
            match p.direction {
                Direction::Input => quote! { #g: ::aluda_runtime::port::InputPort<#msg> },
                Direction::Output => quote! { #g: ::aluda_runtime::port::OutputPort<#msg> },
            }
        })
        .collect();
    let default_bounds: Vec<TokenStream> = generics
        .iter()
        .map(|g| quote! { #g: ::core::default::Default })
        .collect();
    let port_docs: Vec<String> = ports
        .iter()
        .map(|p| {
            format!(
                "Port `{}` ({}) carrying `{}`.",
                p.def.name, p.def.direction, p.def.message_type
            )
        })
        .collect();
    let port_count = ports.len();
    let port_names: Vec<&str> = ports.iter().map(|p| p.def.name.as_str()).collect();
    let port_types: Vec<&str> = ports.iter().map(|p| p.def.message_type.as_str()).collect();
    let port_dirs: Vec<TokenStream> = ports
        .iter()
        .map(|p| match p.direction {
            Direction::Input => quote! { ::aluda_runtime::PortDirection::Input },
            Direction::Output => quote! { ::aluda_runtime::PortDirection::Output },
        })
        .collect();
    let command_count = commands.len();

    let (state_fields, initial_state) = match &binding {
        StateBinding::Stateless => (quote! {}, quote! { #state {} }),
        StateBinding::Fixed { ty, initial } => (
            quote! {
                /// Current state value.
                pub current: #ty,
            },
            quote! { #state { current: #ty::#initial } },
        ),
        StateBinding::Machine { ty, module, .. } => (
            quote! {
                /// Current state value.
                pub current: #ty,
            },
            quote! { #state { current: #module::INITIAL_STATE } },
        ),
    };

    let handle_fn = match &binding {
        StateBinding::Machine { event, module, .. } => {
            let doc = format!(
                "Processes `event` through state machine `{}` and returns the updated component.",
                module
            );
            quote! {
                #[doc = #doc]
                ///
                /// # Errors
                /// If a hook fails, returns this component unchanged together with the error.
                pub fn handle<H: #module::Hooks>(
                    self,
                    event: #event,
                    hooks: &mut H,
                ) -> Result<(Self, #module::Outcome), (Self, #module::StepError<H::Error>)> {
                    match #module::step(self.state.current, event, hooks) {
                        Ok((current, outcome)) => Ok((
                            Self { state: #state { current }, ..self },
                            outcome,
                        )),
                        Err(error) => Err((self, error)),
                    }
                }
            }
        }
        _ => quote! {},
    };

    let config_doc = format!("Configuration for component `{}`.", comp.name);
    let state_doc = format!("State of component `{}`.", comp.name);
    let command_doc = format!("Commands accepted by component `{}`.", comp.name);
    let ports_doc = format!("Typed ports of component `{}`.", comp.name);
    let comp_doc = format!(
        "Component `{}` ({}), holding its configuration, state and ports.",
        comp.name, comp.kind
    );

    Ok(quote! {
        #[doc = #config_doc]
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub struct #config {}

        impl ::aluda_runtime::ComponentConfig for #config {}

        #[doc = #state_doc]
        #[derive(Debug, Clone, Copy, PartialEq)]
        pub struct #state {
            #state_fields
        }

        impl ::aluda_runtime::ComponentState for #state {}

        #[doc = #command_doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum #command {
            #(#commands),*
        }

        impl #command {
            /// Number of commands.
            pub const COUNT: usize = #command_count;
            /// All commands in model order.
            pub const ALL: [Self; #command_count] = [#(Self::#commands),*];
        }

        #[doc = #ports_doc]
        #[derive(Debug, Default)]
        pub struct #ports_ty<#(#generics),*>
        where
            #(#bounds),*
        {
            #(#[doc = #port_docs] pub #fields: #generics),*
        }

        #traces
        #[doc = #comp_doc]
        #[derive(Debug)]
        pub struct #name<#(#generics),*>
        where
            #(#bounds),*
        {
            config: #config,
            state: #state,
            ports: #ports_ty<#(#generics),*>,
        }

        impl<#(#generics),*> #name<#(#generics),*>
        where
            #(#bounds),*
        {
            /// `true` for an active component, `false` for a passive one.
            pub const IS_ACTIVE: bool = #is_active;
            /// Number of ports.
            pub const PORT_COUNT: usize = #port_count;
            /// Port names, inputs first, in model order.
            pub const PORT_NAMES: [&'static str; #port_count] = [#(#port_names),*];
            /// Port directions, aligned with `PORT_NAMES`.
            pub const PORT_DIRECTIONS: [::aluda_runtime::PortDirection; #port_count] = [#(#port_dirs),*];
            /// Port message type names, aligned with `PORT_NAMES`.
            pub const PORT_MESSAGE_TYPES: [&'static str; #port_count] = [#(#port_types),*];
            /// Requirements this component traces to.
            pub const TRACES: [&'static str; #trace_count] = [#(#trace_ids),*];

            /// Builds the component in its initial state with the given ports.
            pub fn with_ports(config: #config, ports: #ports_ty<#(#generics),*>) -> Self {
                Self { config, state: #initial_state, ports }
            }

            /// Returns the component's ports.
            pub fn ports(&self) -> &#ports_ty<#(#generics),*> {
                &self.ports
            }

            #handle_fn
        }

        impl<#(#generics),*> ::aluda_runtime::Component for #name<#(#generics),*>
        where
            #(#bounds,)*
            #(#default_bounds),*
        {
            type Config = #config;
            type State = #state;
            type Ports = #ports_ty<#(#generics),*>;

            const NAME: &'static str = #name_str;
            const ID: ::aluda_runtime::ComponentId = #id;

            fn new(config: Self::Config) -> Result<Self, ::aluda_runtime::InitError> {
                Ok(Self::with_ports(config, ::core::default::Default::default()))
            }

            fn config(&self) -> &Self::Config {
                &self.config
            }

            fn state(&self) -> &Self::State {
                &self.state
            }
        }
    })
}

/// Generates code for every component in the model.
///
/// # Errors
/// Returns an error if a component references an undefined port or state
/// machine, lists a port under the wrong direction or twice, declares a
/// state that conflicts with its state machine or cannot be initialised,
/// or has an invalid or duplicated command name.
pub fn generate_components(model: &Model) -> Result<TokenStream, String> {
    let tokens = model
        .components
        .iter()
        .enumerate()
        .map(|(i, c)| generate_component(model, c, i))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(quote! { #(#tokens)* })
}

#[cfg(test)]
// test code: a panic is a test failure, the intended reporting mechanism
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::indexing_slicing))]
mod tests {
    use super::*;
    use crate::parser::parse_model;

    const BASE: &str = r#"
version: "1.0"
namespace: "t"
types:
  enums:
    - name: S
      repr: u8
      variants: [A, B]
    - name: E
      repr: u8
      variants: [Go]
  structs:
    - name: Nested
      fields:
        - name: inner
          type: S
messages:
  - name: Msg
    fields:
      - name: value
        type: f32
ports:
  - name: input_a
    direction: input
    message_type: Msg
  - name: output_a
    direction: output
    message_type: Msg
state_machines:
  - name: M
    state_type: S
    initial_state: A
    events: E
    states:
      - name: A
    transitions: []
"#;

    fn model_with(components: &str) -> Model {
        parse_model(&format!("{}components:\n{}", BASE, components)).unwrap()
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn undefined_port_is_rejected() {
        let model = model_with("  - name: C\n    kind: passive\n    input_ports: [missing]\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("undefined port 'missing'"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn port_direction_mismatch_is_rejected() {
        let model = model_with("  - name: C\n    kind: passive\n    input_ports: [output_a]\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("declared output"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn state_conflicting_with_machine_is_rejected() {
        let model =
            model_with("  - name: C\n    kind: active\n    state: E\n    state_machine: M\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("differs from state machine"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn undefined_state_machine_is_rejected() {
        let model = model_with("  - name: C\n    kind: active\n    state_machine: Nope\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("undefined state machine"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn struct_state_without_machine_is_rejected() {
        let model = model_with("  - name: C\n    kind: passive\n    state: Nested\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("must be a model enum"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn duplicate_command_is_rejected() {
        let model = model_with("  - name: C\n    kind: passive\n    commands: [arm, Arm]\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("duplicated"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn non_primitive_port_field_is_rejected() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.ports[0].message_type = "Nested".to_string();
        let err = generate_port_messages(&model).unwrap_err();
        assert!(err.contains("field 'inner'"), "{}", err);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn unknown_port_message_type_is_rejected() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.ports[0].message_type = "Unknown".to_string();
        let err = generate_port_messages(&model).unwrap_err();
        assert!(err.contains("not a model message or struct"), "{}", err);
    }

    #[test]
    fn invalid_port_direction_is_rejected() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.ports[0].direction = "sideways".to_string();
        let err = generate_port_messages(&model).unwrap_err();
        assert!(err.contains("must be 'input' or 'output'"), "{}", err);
    }

    #[test]
    fn wire_widths() {
        assert_eq!(WireType::of("f64").map(WireType::width), Some(8));
        assert_eq!(WireType::of("u16").map(WireType::width), Some(2));
        assert_eq!(WireType::of("bool").map(WireType::width), Some(1));
        assert_eq!(WireType::of("String"), None);
    }

    fn component_code(components: &str) -> String {
        generate_components(&model_with(components))
            .unwrap()
            .to_string()
    }

    /// A component without state has an empty state struct and no `handle`.
    /// Verifies: REQ-GEN-011
    #[test]
    fn stateless_component_has_empty_state() {
        let code = component_code("  - name: C\n    kind: passive\n");
        assert!(code.contains("pub struct CState { }"), "{}", code);
        assert!(code.contains("state : CState { }"), "{}", code);
        assert!(!code.contains("fn handle"), "{}", code);
        assert!(
            code.contains("pub const IS_ACTIVE : bool = false"),
            "{}",
            code
        );
        assert!(
            code.contains("const ID : :: aluda_runtime :: ComponentId = 1u16"),
            "{}",
            code
        );
        assert!(
            code.contains("pub const TRACES : [& 'static str ; 0usize] = []"),
            "{}",
            code
        );
    }

    /// A state enum without a state machine starts at its first variant and
    /// has no `handle`.
    /// Verifies: REQ-GEN-011
    #[test]
    fn fixed_state_starts_at_first_variant() {
        let code = component_code("  - name: C\n    kind: passive\n    state: S\n");
        assert!(code.contains("pub current : S"), "{}", code);
        assert!(code.contains("CState { current : S :: A }"), "{}", code);
        assert!(!code.contains("fn handle"), "{}", code);
    }

    /// A linked state machine sets the initial state and generates `handle`;
    /// a matching explicit `state` is accepted. IDs count from 1 in model order.
    /// Verifies: REQ-GEN-011
    #[test]
    fn machine_state_generates_handle() {
        let code = component_code(
            "  - name: C\n    kind: active\n    state_machine: M\n  - name: D\n    kind: active\n    state: S\n    state_machine: M\n    input_ports: [input_a]\n    output_ports: [output_a]\n    commands: [reset_fault]\n",
        );
        assert!(
            code.contains("CState { current : M :: INITIAL_STATE }"),
            "{}",
            code
        );
        assert!(
            code.contains("pub fn handle < H : M :: Hooks >"),
            "{}",
            code
        );
        assert!(
            code.contains("match M :: step (self . state . current , event , hooks)"),
            "{}",
            code
        );
        assert!(
            code.contains("pub const IS_ACTIVE : bool = true"),
            "{}",
            code
        );
        assert!(code.contains("= 2u16"), "{}", code);
        assert!(
            code.contains("InputAPort : :: aluda_runtime :: port :: InputPort < Msg >"),
            "{}",
            code
        );
        assert!(
            code.contains("OutputAPort : :: aluda_runtime :: port :: OutputPort < Msg >"),
            "{}",
            code
        );
        assert!(
            code.contains("pub enum DCommand { ResetFault }"),
            "{}",
            code
        );
        assert!(code.contains("[\"input_a\" , \"output_a\"]"), "{}", code);
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn port_listed_twice_is_rejected() {
        let model =
            model_with("  - name: C\n    kind: passive\n    input_ports: [input_a, input_a]\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("lists port 'input_a' twice"), "{}", err);
    }

    /// Defence in depth: a component referring to a port whose direction is
    /// invalid is rejected even if `generate_port_messages` did not run.
    #[test]
    fn invalid_direction_of_used_port_is_rejected() {
        let mut model = model_with("  - name: C\n    kind: passive\n    input_ports: [input_a]\n");
        model.ports[0].direction = "sideways".to_string();
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("must be 'input' or 'output'"), "{}", err);
    }

    #[test]
    fn invalid_command_name_is_rejected() {
        let model = model_with("  - name: C\n    kind: passive\n    commands: [bad-name]\n");
        let err = generate_components(&model).unwrap_err();
        assert!(err.contains("command name 'bad-name'"), "{}", err);
    }

    #[test]
    fn non_snake_case_port_name_is_rejected() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.ports[0].name = "InputA".to_string();
        let err = generate_port_messages(&model).unwrap_err();
        assert!(
            err.contains("port name 'InputA' must be snake_case"),
            "{}",
            err
        );
    }

    /// Verifies: REQ-GEN-017
    #[test]
    fn port_defined_twice_is_rejected() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.ports[1].name = "input_a".to_string();
        let err = generate_port_messages(&model).unwrap_err();
        assert!(err.contains("Port 'input_a' is defined twice"), "{}", err);
    }

    /// Ports sharing a message type produce one `PortMessage` impl; bool and
    /// number fields are encoded at consecutive offsets.
    /// Verifies: REQ-GEN-011
    #[test]
    fn port_message_layout() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.messages[0].fields.push(Field {
            name: "flag".to_string(),
            field_type: "bool".to_string(),
        });
        let code = generate_port_messages(&model).unwrap().to_string();
        assert_eq!(
            code.matches("impl :: aluda_runtime :: PortMessage for Msg")
                .count(),
            1,
            "{}",
            code
        );
        assert!(
            code.contains("pub const WIRE_SIZE : usize = 5usize"),
            "{}",
            code
        );
        assert!(code.contains("get_mut (0usize .. 4usize)"), "{}", code);
        assert!(code.contains("get_mut (4usize .. 5usize)"), "{}", code);
        assert!(code.contains("[u8 :: from (self . flag)]"), "{}", code);
        assert!(
            code.contains("flag : match buffer . get (4usize)"),
            "{}",
            code
        );
        assert!(code.contains("value : f32 :: from_le_bytes"), "{}", code);
    }

    /// Boundary: exactly `MAX_MESSAGE_SIZE` bytes is accepted, one more is
    /// rejected.
    #[test]
    fn message_size_limit_boundary() {
        let field = |i: usize| Field {
            name: format!("f{}", i),
            field_type: "u8".to_string(),
        };
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.messages[0].fields = (0..MAX_MESSAGE_SIZE).map(field).collect();
        let code = generate_port_messages(&model).unwrap().to_string();
        assert!(code.contains("WIRE_SIZE : usize = 256usize"), "{}", code);
        model.messages[0].fields.push(field(MAX_MESSAGE_SIZE));
        let err = generate_port_messages(&model).unwrap_err();
        assert!(err.contains("is 257 bytes; the maximum is 256"), "{}", err);
    }

    #[test]
    fn struct_message_type_is_found() {
        let mut model = model_with("  - name: C\n    kind: passive\n");
        model.types.structs[0].fields[0].field_type = "u16".to_string();
        model.ports[0].message_type = "Nested".to_string();
        let code = generate_port_messages(&model).unwrap().to_string();
        assert!(code.contains("PortMessage for Nested"), "{}", code);
        assert!(code.contains("PortMessage for Msg"), "{}", code);
    }

    #[test]
    fn wire_widths_of_every_primitive() {
        for (ty, width) in [
            ("u8", 1),
            ("i8", 1),
            ("u16", 2),
            ("i16", 2),
            ("u32", 4),
            ("i32", 4),
            ("f32", 4),
            ("u64", 8),
            ("i64", 8),
            ("f64", 8),
            ("bool", 1),
        ] {
            assert_eq!(WireType::of(ty).map(WireType::width), Some(width), "{}", ty);
        }
    }
}

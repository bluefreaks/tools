use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::catalog::{Catalog, Definition, Policy, TypeRefs};
use crate::wire::Contract;

const HEADER: &str = "// GENERATED CODE - DO NOT MODIFY BY HAND\n\n";

fn pascal(name: &str) -> String {
    name.split(['_', '.'])
        .filter_map(|part| {
            let mut letters = part.chars();
            letters
                .next()
                .map(|first| format!("{}{}", first.to_ascii_uppercase(), letters.as_str()))
        })
        .collect()
}

fn camel(name: &str) -> String {
    const KEYWORDS: &str = "abstract as assert async await break case catch class const continue \
        covariant default deferred do dynamic else enum export extends extension external factory \
        false final finally for Function get hide if implements import in infer interface is late \
        library mixin new null on operator part required rethrow return set show static super \
        switch sync this throw true try typedef var void while with yield";
    let source = pascal(name);
    let mut chars = source.chars();
    let Some(first) = chars.next() else {
        return source;
    };
    let identifier = if first.is_ascii_digit() {
        format!("v{source}")
    } else {
        format!("{}{}", first.to_ascii_lowercase(), chars.as_str())
    };
    if KEYWORDS
        .split_ascii_whitespace()
        .any(|word| word == identifier)
    {
        format!("{identifier}Value")
    } else {
        identifier
    }
}

fn string(value: &str) -> String {
    format!(
        "'{}'",
        value
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('$', "\\$")
    )
}

pub fn event_class(policy: &Policy, name: &str) -> String {
    format!("{}{}", pascal(name), policy.dart_event_suffix)
}

struct Renderer<'a> {
    contract: &'a Contract<'a>,
    policy: &'a Policy,
}

impl Renderer<'_> {
    fn definition(&self, name: &str) -> &Definition {
        self.contract.types[name].definition
    }

    fn type_name(&self, name: &str) -> String {
        format!("{}{}", self.policy.dart_type_prefix, pascal(name))
    }

    fn field_type(&self, name: &str) -> String {
        match self.definition(name) {
            Definition::Int(_) => "int".into(),
            Definition::Id(id) => self.policy.dart_identifiers[&id.identifier]
                .dart_type
                .clone(),
            _ => self.type_name(name),
        }
    }

    fn wire_expression(&self, name: &str, expression: &str) -> String {
        match self.definition(name) {
            Definition::Union(_) => expression.to_owned(),
            Definition::Int(definition) => format!(
                "_bounded({expression}, {}, {})",
                definition.int.min, definition.int.max
            ),
            Definition::Id(_) => format!("{expression}.value"),
            Definition::Enum(_) => format!("{expression}.wireValue"),
        }
    }

    fn render_type(&self, name: &str, definition: &Definition) -> Option<String> {
        let class = self.type_name(name);
        match definition {
            Definition::Enum(definition) => {
                let mut members = String::new();
                for value in &definition.values {
                    writeln!(members, "  {}({}),", camel(value), string(value)).unwrap();
                }
                Some(format!(
                    "enum {class}(final String wireValue) {{\n{members}}}"
                ))
            }
            Definition::Union(definition) => {
                let mut factories = Vec::new();
                let mut classes = Vec::new();
                let mut cases = Vec::new();
                for (variant, fields) in &definition.union {
                    let class_name = format!("{class}{}", pascal(variant));
                    let fields_named = |final_modifier: &str| {
                        if fields.is_empty() {
                            return String::new();
                        }
                        let fields = fields
                            .iter()
                            .map(|(field, type_name)| {
                                format!(
                                    "required {final_modifier}{} {},",
                                    self.field_type(type_name),
                                    camel(field)
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("{{{fields}}}")
                    };
                    factories.push(format!(
                        "  const factory {}({}) = {class_name};",
                        camel(variant),
                        fields_named("")
                    ));
                    classes.push(format!(
                        "final class const {class_name}({}) extends {class};",
                        fields_named("final ")
                    ));
                    let destructured = fields
                        .keys()
                        .map(|field| format!(":final {}", camel(field)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let entries = std::iter::once(format!("key: {}", string(variant)))
                        .chain(fields.iter().map(|(field, type_name)| {
                            format!(
                                "{}: {}",
                                string(field),
                                self.wire_expression(type_name, &camel(field))
                            )
                        }))
                        .collect::<Vec<_>>()
                        .join(", ");
                    cases.push(format!("  {class_name}({destructured}) => {{{entries}}},"));
                }
                Some(format!(
                    "sealed class const {class}() {{\n{}\n}}\n\n{}\n\nMap<String, Object> _{}Parameters(String key, {class} value) => switch (value) {{\n{}\n}};",
                    factories.join("\n"),
                    classes.join("\n\n"),
                    camel(name),
                    cases.join("\n")
                ))
            }
            _ => None,
        }
    }

    fn render_event(&self, name: &str, parameters: &TypeRefs) -> String {
        let class = event_class(self.policy, name);
        let mut wire = String::new();
        let mut minted = String::new();
        let mut fields = String::new();
        for (parameter, type_name) in parameters.iter().collect::<BTreeMap<_, _>>() {
            let field = camel(parameter);
            let definition = self.definition(type_name);
            let field_type = self.field_type(type_name);
            let minted_by = match definition {
                Definition::Id(id) => {
                    let identifier = &self.policy.dart_identifiers[&id.identifier];
                    identifier
                        .mint_on_event_suffix
                        .as_ref()
                        .filter(|suffix| name.ends_with(suffix.as_str()))
                        .and(identifier.constructor.as_deref())
                }
                _ => None,
            };
            if let Some(constructor) = minted_by {
                writeln!(
                    minted,
                    "  final {field_type} {field} = {constructor}({}());\n",
                    self.policy.dart_id_factory
                )
                .unwrap();
            } else {
                writeln!(fields, "  required final {field_type} {field},").unwrap();
            }
            let wire_name = string(parameter);
            if matches!(definition, Definition::Union(_)) {
                writeln!(
                    wire,
                    "    ..._{}Parameters({wire_name}, {field}),",
                    camel(type_name)
                )
                .unwrap();
            } else {
                writeln!(
                    wire,
                    "    {wire_name}: {},",
                    self.wire_expression(type_name, &field)
                )
                .unwrap();
            }
        }
        let constructor = if fields.is_empty() {
            "()".into()
        } else {
            format!("({{\n{fields}}})")
        };
        let constant = if minted.is_empty() { "const " } else { "" };
        let body = if wire.is_empty() {
            "const {}".into()
        } else {
            format!("{{\n{wire}  }}")
        };
        format!(
            "final class {constant}{class}{constructor} extends {} {{\n{minted}  @override\n  String get name => {};\n\n  @override\n  Map<String, Object> get parameters => {body};\n}}",
            self.policy.dart_base_type,
            string(name)
        )
    }

    fn library(&self, catalog: &Catalog, declarations: &str) -> String {
        let base = &self.policy.dart_base_type;
        let parts: String = catalog
            .domains
            .keys()
            .map(|domain| format!("part '{domain}.g.dart';\n"))
            .collect();
        let names: String = self
            .contract
            .live_events()
            .map(|name| format!("    {},\n", string(name)))
            .collect();
        let mut default_signature = Vec::new();
        let mut static_defaults = String::new();
        let mut event_identifiers = String::new();
        for (parameter, type_name) in catalog
            .parameters
            .default_parameters
            .iter()
            .collect::<BTreeMap<_, _>>()
        {
            let wire_name = string(parameter);
            match self.definition(type_name) {
                Definition::Int(_) => {
                    writeln!(static_defaults, "    {wire_name}: contractVersion,").unwrap();
                }
                Definition::Id(_) => {
                    writeln!(
                        event_identifiers,
                        "    {wire_name}: {}(),",
                        self.policy.dart_id_factory
                    )
                    .unwrap();
                }
                Definition::Enum(_) => {
                    let field = camel(parameter);
                    default_signature
                        .push(format!("required {} {field}", self.type_name(type_name)));
                    writeln!(static_defaults, "    {wire_name}: {field}.wireValue,").unwrap();
                }
                Definition::Union(_) => unreachable!("defaults are validated before generation"),
            }
        }
        let version = catalog.parameters.contract_version;
        let imports = string(&self.policy.dart_import);
        let default_signature = if default_signature.is_empty() {
            String::new()
        } else {
            format!("{{{}}}", default_signature.join(", "))
        };
        format!(
            "{HEADER}import {imports};

part 'types.g.dart';
{parts}
sealed class const {base}() {{
  String get name;

  Map<String, Object> get parameters;
}}

{}

abstract final class {base}Names() {{
  static const values = <String>{{
{names}  }};
}}

abstract final class {base}Defaults() {{
  static const contractVersion = {version};

  static Map<String, Object> parameters({default_signature}) => {{
{static_defaults}  }};

  static Map<String, Object> eventParameters({base} event) => {{
    ...event.parameters,
{event_identifiers}  }};
}}

int _bounded(int value, int min, int max) {{
  assert(value >= min && value <= max, 'Analytics value $value is outside $min..$max.');
  return value.clamp(min, max);
}}
",
            declarations.trim_end()
        )
    }
}

pub fn render(
    catalog: &Catalog,
    contract: &Contract<'_>,
    policy: &Policy,
    declarations: &str,
) -> BTreeMap<String, String> {
    let renderer = Renderer { contract, policy };
    let live = contract.live_types(catalog);
    let render_types = |owner: Option<&str>| {
        contract
            .types
            .iter()
            .filter(|&(name, entry)| entry.owner == owner && live.contains(name))
            .filter_map(|(&name, entry)| renderer.render_type(name, entry.definition))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let mut result = BTreeMap::from([
        (
            "events.g.dart".into(),
            renderer.library(catalog, declarations),
        ),
        (
            "types.g.dart".into(),
            format!(
                "{HEADER}part of 'events.g.dart';\n\n{}\n",
                render_types(None)
            ),
        ),
    ]);
    for (name, domain) in &catalog.domains {
        let mut sections = Vec::new();
        let types = render_types(Some(name));
        if !types.is_empty() {
            sections.push(types);
        }
        sections.push(
            domain
                .events
                .iter()
                .filter(|(_, event)| event.retired.is_none())
                .collect::<BTreeMap<_, _>>()
                .iter()
                .map(|(name, event)| renderer.render_event(name, &event.parameters))
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
        result.insert(
            format!("{name}.g.dart"),
            format!(
                "{HEADER}part of 'events.g.dart';\n\n{}\n",
                sections.join("\n\n")
            ),
        );
    }
    result
}

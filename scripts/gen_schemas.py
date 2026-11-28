#!/usr/bin/env python3
"""Ports the FINALES2_schemas models to Rust `model!` declarations.

Reads the serialized capability files of BIG-MAP/FINALES2_schemas (which are
what pydantic generated from the Python classes) and writes the equivalent
Rust sources into crates/finales-schemas/src/. Descriptions are copied
verbatim, including upstream typos, because they are part of the schemas.

    python3 -I scripts/gen_schemas.py <FINALES2_schemas>/src/FINALES2_schemas/serialized_quantities

The generated files are checked in; `cargo test -p finales-schemas` proves
that they reproduce the upstream schemas exactly. Rerun this only when the
upstream schemas change.
"""

import glob
import json
import os
import sys

# Where each upstream class lives, mirroring the Python package layout.
MODULES = {
    "BatteryChemistry": "common",
    "Cell": "common",
    "CellInfo": "common",
    "Chemical": "common",
    "ChemicalInfo": "common",
    "Electrode": "common",
    "Formulation": "common",
    "FormulationComponent": "common",
    "FormulationInfo": "common",
    "Location": "common",
    "MethodMeta": "common",
    "RunInfo": "common",
    "Separator": "common",
    "CapacityCyclingInput": "input::capacity",
    "AssemblyInput": "input::cell_assembly",
    "ConductivityInput": "input::conductivity",
    "CyclingChannelInput": "input::cycling_channel",
    "DegradationEOLInput": "input::degradation_eol",
    "DensityInput": "input::density",
    "ElectrolyteInput": "input::electrolyte",
    "FlowInput": "input::electrolyte",
    "RDFInput": "input::radial_distribution_function",
    "TransportInput": "input::transport",
    "ViscosityInput": "input::viscosity",
    "CapacityCyclingOutput": "output::capacity",
    "AssemblyOutput": "output::cell_assembly",
    "AutoBASSOutput": "output::cell_assembly",
    "ConductivityOutput": "output::conductivity",
    "TwoElectrodeOutput": "output::conductivity",
    "PolynomialInterpolationOutput": "output::conductivity",
    "CyclingChannelOutput": "output::cycling_channel",
    "DegradationEOLOutput": "output::degradation_eol",
    "DegradationModelOutput": "output::degradation_eol",
    "DegradationWorkflowOutput": "output::degradation_eol",
    "DensityOutput": "output::density",
    "VibratingTubeDensimetryOutput": "output::density",
    "ElectrolyteOutput": "output::electrolyte",
    "FlowOutput": "output::electrolyte",
    "RDFOutput": "output::radial_distribution_function",
    "TransportOutput": "output::transport",
    "ViscosityOutput": "output::viscosity",
}

# `MolecularDynamicsOutput` exists once per quantity upstream.
QUANTITY_MODULES = {
    "conductivity": "output::conductivity",
    "density": "output::density",
    "radial_density_function": "output::radial_distribution_function",
}

FIELD_NAMES = {"InChIKey": "inchi_key", "degradationEOL": "degradation_eol"}

# Classes that upstream defines but does not use in any serialized capability.
# Transcribed from the Python sources so the port is complete; the schema
# tests cannot cover them.
MD_NOTE = (
    "The absolute number of molecules for each chemical contained in the formulation."
)
RUN_INFO_NOTE = (
    "The information regarding the formulation and the internal reference, which is common "
    "for all data generated in this run of the method."
)
EXTRA = {
    ("common", "Formulation"): {
        "description": "Subclass",
        "properties": {
            "chemicals": {
                "additionalProperties": {"$ref": "#/$defs/Chemical"},
                "description": (
                    "A dictionary of the chemicals included in the formulation. InChIKeys as keys "
                    "and corresponding Chemical objects as values."
                ),
                "type": "object",
            },
            "chemical_composition": {
                "additionalProperties": {"type": "number"},
                "description": (
                    "A dictionary with the InChIKey as the key and the respective unitless "
                    "fraction of the chemical in the total of the mixture as a value."
                ),
                "type": "object",
            },
            "fraction_type": {
                "description": (
                    "A string defining, what kind of a fraction is given in the formulation. This "
                    "can be for example molar fractions, volume fractions, mass fractions,.... At "
                    "the moment only molar fractions are supported."
                ),
                "type": "string",
            },
        },
        "required": ["chemicals", "chemical_composition", "fraction_type"],
    },
    ("input::viscosity", "ViscosityInput"): {
        "description": (
            "\n    Parameters to be used with the following quantities:\n"
            "    `viscosity` - `rolling_ball_viscometry`\n    "
        ),
        "properties": {
            "formulation": {
                "description": (
                    "This is a formulation defining the Chemicals contained in the sample and "
                    "their fraction in the total mixture."
                ),
                "items": {"$ref": "#/$defs/FormulationComponent"},
                "type": "array",
            },
            "temperature": {
                "anyOf": [{"type": "number"}, {"type": "null"}],
                "default": None,
                "description": "This is the temperature of measuring cell. Unit: kelvin",
                "unit": "kelvin",
            },
        },
        "required": ["formulation"],
    },
    ("output::radial_distribution_function", "MolecularDynamicsOutput"): {
        "description": (
            "\n    Results returned from the following quantities:\n"
            "    'radial_density_function' - 'molecular_dynamics_RDF'\n    "
        ),
        "properties": {
            "run_info": {"allOf": [{"$ref": "#/$defs/RunInfo"}], "description": RUN_INFO_NOTE},
            "RDF": {
                "allOf": [{"$ref": "#/$defs/RDFOutput"}],
                "description": "The ouptut of RDF calculations.",
            },
            "conductivity": {
                "anyOf": [{"$ref": "#/$defs/ConductivityOutput"}, {"type": "null"}],
                "default": None,
                "description": (
                    "The output generated for the conductivity data, which were generated as a "
                    "side result."
                ),
            },
            "density": {
                "anyOf": [{"$ref": "#/$defs/DensityOutput"}, {"type": "null"}],
                "default": None,
                "description": (
                    "The ouptut of density calculations, which were generated as a side result."
                ),
            },
            "number_molecules_per_component": {
                "anyOf": [
                    {"additionalProperties": {"type": "integer"}, "type": "object"},
                    {"type": "null"},
                ],
                "default": None,
                "description": MD_NOTE,
            },
        },
        "required": ["run_info", "RDF"],
    },
}

RUST_KEYWORDS = {
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
    "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro", "override",
    "priv", "typeof", "unsized", "virtual", "yield", "try", "gen",
}

PRIMITIVES = {"string": "String", "number": "f64", "integer": "i64", "boolean": "bool"}
KNOWN_FIELD_KEYS = {
    "allOf", "anyOf", "default", "description", "title", "type", "items", "prefixItems",
    "additionalProperties", "maxItems", "minItems", "unit", "units",
}


def rust_field_name(name):
    if name in FIELD_NAMES:
        return FIELD_NAMES[name]
    return name.lower()


def rust_string(text):
    return json.dumps(text, ensure_ascii=False)


def module_of(name, quantity):
    if name == "MolecularDynamicsOutput":
        return QUANTITY_MODULES[quantity]
    return MODULES[name]


def type_path(name, target_module, here):
    if target_module in ("common", here):
        return name
    return "crate::" + target_module + "::" + name


class Generator:
    def __init__(self):
        self.models = {}  # (module, name) -> schema body
        self.capabilities = []  # (quantity, method, input path, output path)

    def add_model(self, module, name, body):
        key = (module, name)
        body = {k: v for k, v in body.items() if k not in ("$defs", "title", "type")}
        if key in self.models and self.models[key] != body:
            raise SystemExit(f"conflicting definitions for {module}::{name}")
        self.models[key] = body

    def load(self, path):
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
        quantity = os.path.basename(os.path.dirname(path))
        paths = []
        for part in ("json_schema_specifications", "json_schema_result_output"):
            schema = data[part]
            for name, body in schema.get("$defs", {}).items():
                self.add_model(module_of(name, quantity), name, body)
            module = module_of(schema["title"], quantity)
            self.add_model(module, schema["title"], schema)
            paths.append(module + "::" + schema["title"])
        self.capabilities.append((data["quantity"], data["method"], paths[0], paths[1]))

    def inner_type(self, schema, here):
        if "$ref" in schema:
            name = schema["$ref"].rsplit("/", 1)[1]
            candidates = [m for (m, n) in self.models if n == name]
            # A same-named model in this module wins (MolecularDynamicsOutput).
            module = here if here in candidates else candidates[0]
            return type_path(name, module, here)
        kind = schema.get("type")
        if kind in PRIMITIVES:
            return PRIMITIVES[kind]
        if kind == "array" and "prefixItems" in schema:
            items = [self.inner_type(i, here) for i in schema["prefixItems"]]
            if items != ["f64", "f64"]:
                raise SystemExit(f"unsupported tuple {items}")
            return "(f64, f64)"
        if kind == "array":
            return "Vec<" + self.inner_type(schema["items"], here) + ">"
        if kind == "object" and "additionalProperties" in schema:
            return "BTreeMap<String, " + self.inner_type(schema["additionalProperties"], here) + ">"
        raise SystemExit(f"unsupported schema {schema}")

    def field_type(self, schema, here):
        unknown = set(schema) - KNOWN_FIELD_KEYS
        if unknown:
            raise SystemExit(f"unsupported field keywords {unknown}")
        if "anyOf" in schema:
            first, second = schema["anyOf"]
            if second != {"type": "null"} or schema.get("default", 0) is not None:
                raise SystemExit(f"unsupported anyOf {schema}")
            return "Option<" + self.inner_type(first, here) + ">"
        if "allOf" in schema:
            (only,) = schema["allOf"]
            return self.inner_type(only, here)
        return self.inner_type(schema, here)

    def model_source(self, module, name, indent):
        body = self.models[(module, name)]
        pad = " " * indent
        lines = []
        doc = body.get("description")
        head = f"{pad}pub struct {name}"
        if doc is not None:
            head += ": " + rust_string(doc)
        lines.append(f"{pad}model! {{")
        lines.append("    " + head + " {")
        required = set(body.get("required", []))
        seen = set()
        for field, schema in body["properties"].items():
            rust_name = rust_field_name(field)
            if rust_name in seen or not rust_name.isidentifier() or rust_name in RUST_KEYWORDS:
                raise SystemExit(f"{name}.{field}: cannot be used as a Rust field name")
            seen.add(rust_name)
            if schema.get("title", field.title().replace("_", " ")) != field.title().replace("_", " "):
                raise SystemExit(f"{name}.{field}: custom titles are not supported")
            rust_type = self.field_type(schema, module)
            if (field in required) == rust_type.startswith("Option<"):
                raise SystemExit(f"{name}.{field}: required flag and type disagree")
            decl = rust_name
            if rust_name != field:
                decl += " as " + rust_string(field)
            extras = [f"{k} = {rust_string(schema[k])}" for k in ("unit", "units") if k in schema]
            if extras:
                decl += " [" + ", ".join(extras) + "]"
            lines.append(f"{pad}        {decl}: {rust_type} =>")
            lines.append(f"{pad}            {rust_string(schema['description'])},")
        lines.append(f"{pad}    }}")
        lines.append(f"{pad}}}")
        return "\n".join(lines)

    def write(self, out_dir):
        for key, body in EXTRA.items():
            self.models.setdefault(key, body)

        header = (
            "// Generated by scripts/gen_schemas.py from BIG-MAP/FINALES2_schemas (MIT).\n"
            "// Descriptions are upstream text, kept verbatim because they are part of the\n"
            "// published schemas. Do not edit by hand; rerun the generator instead.\n\n"
        )
        by_module = {}
        for module, name in sorted(self.models):
            by_module.setdefault(module, []).append(name)

        common = header + "use crate::model;\nuse std::collections::BTreeMap;\n\n"
        common += "\n\n".join(self.model_source("common", n, 0) for n in by_module["common"]) + "\n"
        with open(os.path.join(out_dir, "common.rs"), "w", encoding="utf-8") as handle:
            handle.write(common)

        for group in ("input", "output"):
            text = header
            for module in sorted(m for m in by_module if m.startswith(group + "::")):
                names = by_module[module]
                sources = [self.model_source(module, n, 4) for n in names]
                uses_map = any("BTreeMap<" in s for s in sources)
                uses_common = any(
                    self._uses_common(module, n) for n in names
                )
                text += f"pub mod {module.split('::')[1]} {{\n"
                if uses_common:
                    text += "    #[allow(unused_imports)]\n    use crate::common::*;\n"
                text += "    use crate::model;\n"
                if uses_map:
                    text += "    use std::collections::BTreeMap;\n"
                text += "\n" + "\n\n".join(sources) + "\n}\n\n"
            with open(os.path.join(out_dir, group + ".rs"), "w", encoding="utf-8") as handle:
                handle.write(text.rstrip("\n") + "\n")

        registry = header + "use crate::Capability;\n\n"
        registry += "/// Every capability published in FINALES2_schemas, in upstream order.\n"
        registry += "pub fn capabilities() -> Vec<Capability> {\n    vec![\n"
        for quantity, method, inp, out in self.capabilities:
            registry += (
                f"        Capability::of::<crate::{inp}, crate::{out}>(\n"
                f"            {rust_string(quantity)},\n            {rust_string(method)},\n        ),\n"
            )
        registry += "    ]\n}\n"
        with open(os.path.join(out_dir, "registry.rs"), "w", encoding="utf-8") as handle:
            handle.write(registry)

    def _uses_common(self, module, name):
        text = json.dumps(self.models[(module, name)])
        return any(
            f'"#/$defs/{n}"' in text for (m, n) in self.models if m == "common"
        )


def main():
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    here = os.path.dirname(os.path.abspath(__file__))
    out_dir = os.path.join(here, "..", "crates", "finales-schemas", "src")
    generator = Generator()
    # Same order as upstream's generate_schemas.py, which is the order the
    # reference deployment registered the capabilities in.
    order = [
        "conductivity/two_electrode", "conductivity/molecular_dynamics",
        "conductivity/polynomial_interpolation", "density/vibrating_tube_densimetry",
        "density/molecular_dynamics", "degradationEOL/degradation_model",
        "cell_assembly/autobass_assembly", "electrolyte/flow", "capacity/cycling",
        "cycling_channel/service", "transport/transport_service",
        "radial_density_function/molacular_dynamics", "degradationEOL/degradation_workflow",
    ]
    found = sorted(glob.glob(os.path.join(sys.argv[1], "*", "*.json")))
    if len(found) != len(order):
        raise SystemExit(f"expected {len(order)} capability files, found {len(found)}")
    for entry in order:
        generator.load(os.path.join(sys.argv[1], entry + ".json"))
    generator.write(out_dir)
    print(f"wrote {len(generator.models)} models and {len(generator.capabilities)} capabilities")


if __name__ == "__main__":
    main()

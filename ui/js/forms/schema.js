// Reading JSON Schema as published for FINALES capabilities (pydantic
// output: $defs, allOf-wrapped references, anyOf [T, null] for optional
// fields).

/** Follows references and unwraps single-element allOf; the wrapper's
    description, title and unit win over the target's. */
export function resolve(schema, root) {
  let current = schema || {};
  for (let i = 0; i < 20; i += 1) {
    if (current.$ref) {
      const path = current.$ref.replace(/^#\//, "").split("/").map((part) => part.replace(/~1/g, "/").replace(/~0/g, "~"));
      let target = root;
      for (const part of path) target = target !== null && typeof target === "object" && Object.hasOwn(target, part) ? target[part] : undefined;
      const { $ref, ...rest } = current;
      current = { ...(target || {}), ...rest };
    } else if (Array.isArray(current.allOf) && current.allOf.length === 1) {
      const { allOf, ...rest } = current;
      current = { ...resolve(allOf[0], root), ...rest };
    } else {
      break;
    }
  }
  return current;
}

/** For `anyOf [T, null]` returns [T, true]; otherwise [schema, false]. */
export function optionalOf(schema, root) {
  const resolved = resolve(schema, root);
  if (Array.isArray(resolved.anyOf)) {
    const real = resolved.anyOf.filter((option) => resolve(option, root).type !== "null");
    if (real.length === 1 && real.length < resolved.anyOf.length) {
      const { anyOf, default: _default, ...rest } = resolved;
      return [{ ...resolve(real[0], root), ...rest }, true];
    }
  }
  return [resolved, false];
}

/** A short name for the type, for tables: "number", "list of Location". */
export function typeLabel(schema, root) {
  const [s] = optionalOf(schema, root);
  if (s.enum) return s.enum.map((v) => JSON.stringify(v)).join(" | ");
  if (s.type === "array") {
    if (Array.isArray(s.prefixItems)) return `(${s.prefixItems.map((item) => typeLabel(item, root)).join(", ")})`;
    return `list of ${typeLabel(s.items || {}, root)}`;
  }
  if (s.type === "object") {
    if (s.properties) return s.title || "object";
    if (s.additionalProperties && typeof s.additionalProperties === "object") return `map of ${typeLabel(s.additionalProperties, root)}`;
    return "object";
  }
  if (s.type === "string") return "text";
  if (s.type === "boolean") return "yes/no";
  if (Array.isArray(s.anyOf)) return s.anyOf.map((option) => typeLabel(option, root)).join(" or ");
  return s.type || "any";
}

/** The properties of an object schema, in order. */
export function fields(schema, root = schema) {
  const [object] = optionalOf(schema, root);
  const required = new Set(object.required || []);
  return Object.entries(object.properties || {}).map(([name, raw]) => {
    const [resolved, optional] = optionalOf(raw, root);
    return {
      name,
      schema: resolved,
      required: required.has(name) && !optional,
      type: typeLabel(raw, root),
      unit: resolved.unit || resolved.units || "",
      description: resolved.description || "",
    };
  });
}

/** A starting value for a schema: required fields present, lists empty. */
export function blank(schema, root = schema) {
  const [s] = optionalOf(schema, root);
  if (s.default !== undefined && s.default !== null) return structuredClone(s.default);
  if (s.enum) return s.enum[0];
  switch (s.type) {
    case "object": {
      const value = {};
      for (const field of fields(s, root)) if (field.required) value[field.name] = blank(field.schema, root);
      return value;
    }
    case "array":
      return Array.isArray(s.prefixItems) ? s.prefixItems.map((item) => blank(item, root)) : [];
    case "string":
      return "";
    case "boolean":
      return false;
    default:
      return null;
  }
}

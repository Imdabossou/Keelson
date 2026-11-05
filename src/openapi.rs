//! An OpenAPI 3 document generated from the resource definitions, so it can never drift from the API.
use crate::meta::{self, Field};
use axum::Json;
use serde_json::{Map, Value, json};

fn schema(f: &Field) -> Value {
    match f.kind {
        "int" => json!({"type": "integer"}),
        "money" | "qty" | "decimal" => json!({"type": "number"}),
        "bool" => json!({"type": "boolean"}),
        "date" => json!({"type": "string", "format": "date"}),
        "datetime" | "datetime_edit" => json!({"type": "string", "format": "date-time"}),
        "enum" => json!({"type": "string", "enum": f.options}),
        "tags" => json!({"type": "array", "items": {"type": "string"}}),
        "json" => json!({"type": "object"}),
        "ref" if f.target == Some("currencies") => json!({"type": "string"}),
        "ref" => json!({"type": "string", "format": "uuid"}),
        _ => json!({"type": "string"}),
    }
}

fn object(fields: &[Field]) -> Map<String, Value> {
    let mut props = Map::new();
    for f in fields {
        let mut s = schema(f);
        s["title"] = json!(f.label);
        if f.readonly {
            s["readOnly"] = json!(true);
        }
        props.insert(f.name.to_string(), s);
    }
    props
}

pub async fn document() -> Json<Value> {
    let mut paths = Map::new();
    let mut schemas = Map::new();
    for r in meta::RESOURCES.iter() {
        let mut props = object(&r.fields);
        props.insert("id".into(), json!({"type": "string", "format": "uuid", "readOnly": true}));
        props.insert("version".into(), json!({"type": "integer", "description": "Send back when updating, to detect conflicting edits."}));
        if let Some(l) = &r.lines {
            props.insert("lines".into(), json!({"type": "array", "items": {"type": "object", "properties": object(&l.fields)}}));
        }
        let required: Vec<&str> = r.fields.iter().filter(|f| f.required && !f.readonly && f.default.is_none()).map(|f| f.name).collect();
        schemas.insert(r.name.to_string(), json!({"type": "object", "title": r.singular, "properties": props, "required": required}));
        let reference = json!({"$ref": format!("#/components/schemas/{}", r.name)});
        let ok = json!({"200": {"description": "OK", "content": {"application/json": {"schema": reference}}}});
        let tag = meta::MODULES.iter().find(|m| m.0 == r.module).map(|m| m.1).unwrap_or(r.module);
        let mut coll = Map::new();
        coll.insert("get".into(), json!({"tags": [tag], "summary": format!("List {}", r.title.to_lowercase()), "parameters": [
            {"name":"q","in":"query","schema":{"type":"string"}},{"name":"limit","in":"query","schema":{"type":"integer","maximum":500}},
            {"name":"offset","in":"query","schema":{"type":"integer"}},{"name":"sort","in":"query","schema":{"type":"string"}},{"name":"dir","in":"query","schema":{"type":"string","enum":["asc","desc"]}}],
            "responses": {"200": {"description": "Rows and total count"}}}));
        let body = json!({"content": {"application/json": {"schema": reference}}});
        if r.can_create {
            coll.insert("post".into(), json!({"tags": [tag], "summary": format!("Create {}", r.singular.to_lowercase()), "requestBody": body, "responses": ok}));
        }
        paths.insert(format!("/api/r/{}", r.name), Value::Object(coll));
        let idp = json!({"name":"id","in":"path","required":true,"schema":{"type":"string","format":"uuid"}});
        let mut item = Map::new();
        item.insert("get".into(), json!({"tags":[tag], "summary": format!("Read {}", r.singular.to_lowercase()), "parameters":[idp], "responses": ok}));
        if r.can_edit {
            item.insert("put".into(), json!({"tags":[tag], "summary": format!("Update {}", r.singular.to_lowercase()), "parameters":[idp], "requestBody": body, "responses": ok}));
        }
        if r.can_delete {
            item.insert("delete".into(), json!({"tags":[tag], "summary": format!("Delete {}", r.singular.to_lowercase()), "parameters":[idp], "responses": {"200":{"description":"Deleted"}}}));
        }
        paths.insert(format!("/api/r/{}/{{id}}", r.name), Value::Object(item));
        for a in &r.actions {
            paths.insert(
                format!("/api/r/{}/{{id}}/actions/{}", r.name, a.name),
                json!({"post": {"tags":[tag], "summary": a.label, "parameters":[idp],
                    "requestBody": {"required": false, "content": {"application/json": {"schema": {"type":"object","properties": object(&a.params)}}}},
                    "responses": {"200":{"description":"The updated record, and where to go next if a new document was created"}}}}),
            );
        }
        for a in &r.collection_actions {
            paths.insert(
                format!("/api/r/{}/actions/{}", r.name, a.name),
                json!({"post": {"tags":[tag], "summary": a.label, "requestBody": {"content": {"application/json": {"schema": {"type":"object","properties": object(&a.params)}}}}, "responses": {"200":{"description":"A short result message"}}}}),
            );
        }
    }
    for rep in meta::REPORTS.iter() {
        let params: Vec<Value> = rep.params.iter().map(|f| json!({"name": f.name, "in": "query", "required": f.required && f.default.is_none(), "schema": schema(f)})).collect();
        paths.insert(format!("/api/reports/{}", rep.name), json!({"get": {"tags": ["Reports"], "summary": rep.title, "parameters": params, "responses": {"200": {"description": "Columns and rows"}}}}));
    }
    Json(json!({
        "openapi": "3.0.3",
        "info": {"title": "Keelson API", "version": env!("CARGO_PKG_VERSION"), "description": "Authenticate with a session cookie or an API token: Authorization: Bearer ks_..."},
        "security": [{"bearer": []}],
        "paths": paths,
        "components": {"schemas": schemas, "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer"}}}
    }))
}

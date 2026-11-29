//! The oversight route (H131): `GET /api/v1/oversight`, the same sample `workgraph ps` takes with
//! the default thresholds.

use wg_iface::http::groups::RouteSpec;
use wg_runtime::{App, RouteAnswer, RouteGroup, RouteRequest};
use wg_types::{Permission, WgError};

use crate::service;
use crate::spec;

/// The operations of the group: H131.
pub const SPECS: [RouteSpec; 1] = [RouteSpec {
    id: "H131",
    method: "GET",
    path: "/api/v1/oversight",
    status: 200,
    query: &[],
    body: None,
}];

/// The group as the feature descriptor takes it.
pub const GROUP: RouteGroup = RouteGroup {
    specs: &SPECS,
    run: |app, id, request| run(app, id, request).map(RouteAnswer::Json),
};

fn run(app: &mut App, id: &str, request: RouteRequest) -> Result<wg_json::Value, WgError> {
    match id {
        "H131" => {
            request.context.require(&[Permission::WorkspaceRead])?;
            let document = document(app)?;
            Ok(wg_json::to_value(&document))
        }
        other => Err(WgError::workgraph(format!("route {other} has no handler"))),
    }
}

/// The sample as the JSON document, with the default thresholds and roots.
pub fn document(app: &App) -> Result<serde_json::Value, WgError> {
    let options = spec::options_from_json(&serde_json::Value::Null);
    let tracks = service::tracks_path(app.paths.data_dir().as_str());
    Ok(service::sample(&tracks, &options, service::now_unix())?.document)
}

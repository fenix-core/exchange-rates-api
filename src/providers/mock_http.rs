// src/providers/mock_http.rs
//
// Tiny in-process HTTP server for provider tests: serves one canned
// response and records the request (path + query + headers) so tests can
// assert what the provider sent — or, with `serve_routes`, a few canned
// paths. Bound to an ephemeral localhost port.

use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;

#[derive(Debug, Clone, Default)]
pub struct Recorded {
	pub path_and_query: String,
	pub headers:        HeaderMap,
}

#[derive(Clone)]
struct Canned {
	status:   StatusCode,
	body:     String,
	headers:  Vec<(&'static str, &'static str)>,
	recorded: Arc<Mutex<Option<Recorded>>>,
}

async fn respond(State(canned): State<Canned>, request: Request) -> Response {
	*canned.recorded.lock().unwrap() = Some(Recorded {
		path_and_query: request.uri().path_and_query().map(|value| value.to_string()).unwrap_or_default(),
		headers:        request.headers().clone(),
	});
	let mut response = (canned.status, canned.body.clone()).into_response();
	for (name, value) in &canned.headers {
		response
			.headers_mut()
			.insert(HeaderName::from_static(name), HeaderValue::from_static(value));
	}
	response
}

/// Serve `body` with `status` on every path. Returns the base URL
/// (`http://127.0.0.1:PORT`) and a handle to the recorded request.
pub async fn serve(
	status:  StatusCode,
	body:    &str,
	headers: Vec<(&'static str, &'static str)>,
) -> (String, Arc<Mutex<Option<Recorded>>>) {
	let recorded = Arc::new(Mutex::new(None));
	let canned = Canned { status, body: body.to_string(), headers, recorded: Arc::clone(&recorded) };
	let app = Router::new().fallback(respond).with_state(canned);
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	tokio::spawn(async move {
		axum::serve(listener, app).await.unwrap();
	});
	(format!("http://{address}"), recorded)
}

/// One canned route for [`serve_routes`].
#[derive(Clone)]
pub struct Route {
	pub path:   &'static str,
	pub status: StatusCode,
	pub body:   Vec<u8>,
}

#[derive(Clone)]
struct Routes {
	routes:    Arc<Vec<Route>>,
	requested: Arc<Mutex<Vec<String>>>,
}

async fn respond_route(State(routes): State<Routes>, request: Request) -> Response {
	let path = request.uri().path().to_string();
	routes.requested.lock().unwrap().push(path.clone());
	match routes.routes.iter().find(|route| route.path == path) {
		Some(route) => (route.status, route.body.clone()).into_response(),
		None => StatusCode::NOT_FOUND.into_response(),
	}
}

/// Serve several paths (anything else → 404). Returns the base URL and the
/// paths requested, in order.
pub async fn serve_routes(routes: Vec<Route>) -> (String, Arc<Mutex<Vec<String>>>) {
	let requested = Arc::new(Mutex::new(Vec::new()));
	let state = Routes { routes: Arc::new(routes), requested: Arc::clone(&requested) };
	let app = Router::new().fallback(respond_route).with_state(state);
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	tokio::spawn(async move {
		axum::serve(listener, app).await.unwrap();
	});
	(format!("http://{address}"), requested)
}

use std::{fs, path::Path, time::SystemTime};

use chrono::{DateTime, Utc};
use reqwest::{Method, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::domain::{
    provisioning::{NAMESPACE, RegistrationIdentity},
    reservations::Reservation,
};

use super::super::{internal::read_json, kubernetes::KubernetesClient};

const REGISTRATION_LABEL: &str = "games.astroneer-cluster.github.io/registration-uid";
const MAX_OBJECT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Template {
    revision: String,
    resources: [Value; 5],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrepareError {
    Unavailable,
    ResourceConflict,
    AdmissionDenied,
}

impl Template {
    pub(super) fn load(path: &Path, revision: &str) -> Result<Self, &'static str> {
        let file = fs::read(path).map_err(|_| "cannot read provisioning template")?;
        let template: Self =
            serde_json::from_slice(&file).map_err(|_| "invalid provisioning template")?;
        if template.revision != revision {
            return Err("provisioning template revision mismatch");
        }
        Ok(template)
    }

    pub(super) async fn prepare(
        &self,
        client: &KubernetesClient,
        identity: &RegistrationIdentity<'_>,
        revision: &str,
        assignment: &Reservation,
    ) -> Result<(), PrepareError> {
        if self.revision != revision {
            return Err(PrepareError::Unavailable);
        }
        let resources = self.render(identity, assignment)?;
        let claim = resources[4].expected["spec"]["volumeClaimTemplates"]
            .as_array()
            .filter(|claims| claims.len() == 1 && claims[0]["metadata"]["name"] == "saved")
            .ok_or(PrepareError::ResourceConflict)?;
        verify_claim(client, identity, &claim[0]["spec"]).await?;
        for resource in &resources {
            resource.create_or_verify(client).await?;
        }
        verify_ready_credential(client, identity).await
    }

    fn render(
        &self,
        identity: &RegistrationIdentity<'_>,
        assignment: &Reservation,
    ) -> Result<Vec<Resource>, PrepareError> {
        let id = identity.id;
        let expected = [
            ("v1", "ConfigMap", format!("{id}-config"), "configmaps"),
            ("v1", "Service", format!("{id}-pods"), "services"),
            ("v1", "Service", format!("{id}-game"), "services"),
            ("v1", "Service", format!("{id}-checker"), "services"),
            ("apps/v1", "StatefulSet", id.to_owned(), "statefulsets"),
        ];
        self.resources
            .iter()
            .zip(expected)
            .map(|(resource, (api, kind, name, plural))| {
                let mut resource = resource.clone();
                substitute(&mut resource, identity, assignment)?;
                if resource["apiVersion"] != api
                    || resource["kind"] != kind
                    || resource["metadata"]["name"] != name
                    || resource["metadata"]["namespace"] != NAMESPACE
                    || !label_matches(&resource, identity)
                    || (kind == "StatefulSet" && resource["spec"]["replicas"] != 0)
                {
                    return Err(PrepareError::ResourceConflict);
                }
                let prefix = if api == "v1" { "/api" } else { "/apis" };
                Ok(Resource {
                    collection: format!("{prefix}/{api}/namespaces/{NAMESPACE}/{plural}"),
                    name,
                    expected: resource,
                })
            })
            .collect()
    }
}

fn substitute(
    value: &mut Value,
    identity: &RegistrationIdentity<'_>,
    assignment: &Reservation,
) -> Result<(), PrepareError> {
    match value {
        Value::String(text) if text == "${PORT}" => *value = json!(assignment.port),
        Value::String(text) if text == "${GAME_SERVICE_PORT}" => {
            *value = json!(assignment.game_service_port);
        }
        Value::String(text) => {
            *text = text
                .replace("${SERVER_ID}", identity.id)
                .replace("${UID}", identity.uid)
                .replace("${IPV4}", &assignment.ipv4.to_string())
                .replace("${PORT_TEXT}", &assignment.port.to_string());
            if text.contains("${") {
                return Err(PrepareError::ResourceConflict);
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                substitute(value, identity, assignment)?;
            }
        }
        Value::Array(items) => {
            for value in items {
                substitute(value, identity, assignment)?;
            }
        }
        _ => (),
    }
    Ok(())
}

struct Resource {
    collection: String,
    name: String,
    expected: Value,
}

impl Resource {
    async fn create_or_verify(&self, client: &KubernetesClient) -> Result<(), PrepareError> {
        let path = format!("{}/{}", self.collection, self.name);
        if let Some(found) = read(client, &path).await? {
            return self.verify(&found);
        }
        let request = client
            .request(Method::POST, &self.collection)
            .await
            .map_err(|_| PrepareError::Unavailable)?
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&self.expected).map_err(|_| PrepareError::ResourceConflict)?);
        if let Ok(response) = request.send().await {
            match response.status() {
                StatusCode::CREATED => {
                    if let Some(found) = read_json(response, MAX_OBJECT_BYTES).await {
                        return self.verify(&found);
                    }
                }
                StatusCode::FORBIDDEN
                | StatusCode::UNPROCESSABLE_ENTITY
                | StatusCode::BAD_REQUEST => {
                    return Err(PrepareError::AdmissionDenied);
                }
                _ => (),
            }
        }
        // Kubernetes may have committed an object even when the creation response was lost.
        let found = read(client, &path)
            .await?
            .ok_or(PrepareError::Unavailable)?;
        self.verify(&found)
    }

    fn verify(&self, found: &Value) -> Result<(), PrepareError> {
        let expected = &self.expected;
        if !current_object(found, &self.name, &expected["kind"])
            || !matches_template(found, expected)
            || found["spec"]["selector"] != expected["spec"]["selector"]
            || (expected["kind"] == "ConfigMap" && found["data"] != expected["data"])
            || (expected["kind"] == "Service" && has_external_service_fields(&found["spec"]))
        {
            return Err(PrepareError::ResourceConflict);
        }
        Ok(())
    }
}

fn has_external_service_fields(spec: &Value) -> bool {
    spec["externalIPs"]
        .as_array()
        .is_some_and(|addresses| !addresses.is_empty())
        || spec["externalName"]
            .as_str()
            .is_some_and(|name| !name.is_empty())
        || spec["loadBalancerIP"]
            .as_str()
            .is_some_and(|ip| !ip.is_empty())
        || spec["healthCheckNodePort"]
            .as_u64()
            .is_some_and(|port| port != 0)
        || spec["ports"].as_array().is_some_and(|ports| {
            ports
                .iter()
                .any(|port| port["nodePort"].as_u64().is_some_and(|number| number != 0))
        })
}

// Kubernetes defaults fields on create. Provided fields and ordered lists must match exactly.
fn matches_template(found: &Value, expected: &Value) -> bool {
    match expected {
        Value::Object(expected) => found.as_object().is_some_and(|found| {
            expected.iter().all(|(name, value)| {
                found
                    .get(name)
                    .is_some_and(|other| matches_template(other, value))
            })
        }),
        Value::Array(expected) => found.as_array().is_some_and(|found| {
            found.len() == expected.len()
                && found
                    .iter()
                    .zip(expected)
                    .all(|(found, expected)| matches_template(found, expected))
        }),
        _ => found == expected,
    }
}

fn label_matches(object: &Value, identity: &RegistrationIdentity<'_>) -> bool {
    let labels = &object["metadata"]["labels"];
    labels[REGISTRATION_LABEL] == identity.uid
        && labels["app.kubernetes.io/name"] == "astroneer-game"
        && labels["app.kubernetes.io/instance"] == identity.id
}

fn current_object(object: &Value, name: &str, kind: &Value) -> bool {
    object["kind"] == *kind
        && object["metadata"]["name"] == name
        && object["metadata"]["namespace"] == NAMESPACE
        && object["metadata"]["deletionTimestamp"].is_null()
        && object["metadata"]["uid"]
            .as_str()
            .is_some_and(|uid| !uid.trim().is_empty())
}

async fn verify_claim(
    client: &KubernetesClient,
    identity: &RegistrationIdentity<'_>,
    expected_spec: &Value,
) -> Result<(), PrepareError> {
    let name = format!("saved-{}-0", identity.id);
    let path = format!("/api/v1/namespaces/{NAMESPACE}/persistentvolumeclaims/{name}");
    let Some(claim) = read(client, &path).await? else {
        return Ok(());
    };
    if !current_object(&claim, &name, &json!("PersistentVolumeClaim"))
        || claim["apiVersion"] != "v1"
        || !label_matches(&claim, identity)
        || !matches_template(&claim["spec"], expected_spec)
    {
        return Err(PrepareError::ResourceConflict);
    }
    if claim["status"]["phase"] != "Bound"
        || claim["spec"]["volumeName"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err(PrepareError::Unavailable);
    }
    Ok(())
}

pub(super) async fn verify_ready_credential(
    client: &KubernetesClient,
    identity: &RegistrationIdentity<'_>,
) -> Result<(), PrepareError> {
    let id = identity.id;
    let readiness_name = format!("{id}-checker-ready");
    let path = format!("/api/v1/namespaces/{NAMESPACE}/configmaps/{readiness_name}");
    let ready = read(client, &path)
        .await?
        .ok_or(PrepareError::Unavailable)?;
    if !current_object(&ready, &readiness_name, &json!("ConfigMap"))
        || ready["apiVersion"] != "v1"
        || ready["data"]["registrationUid"] != identity.uid
        || ready["data"]["secretName"] != format!("{id}-checker-health-tls")
        || ready["data"]["dnsName"] != format!("{id}-checker.{NAMESPACE}.svc")
    {
        return Err(PrepareError::ResourceConflict);
    }
    if ready["data"]["notAfter"]
        .as_str()
        .and_then(|text| text.parse::<DateTime<Utc>>().ok())
        .is_none_or(|expires| expires <= DateTime::<Utc>::from(SystemTime::now()))
    {
        return Err(PrepareError::Unavailable);
    }
    Ok(())
}

async fn read(client: &KubernetesClient, path: &str) -> Result<Option<Value>, PrepareError> {
    let response = client
        .request(Method::GET, path)
        .await
        .map_err(|_| PrepareError::Unavailable)?
        .send()
        .await
        .map_err(|_| PrepareError::Unavailable)?;
    match response.status() {
        StatusCode::OK => read_json(response, MAX_OBJECT_BYTES)
            .await
            .map(Some)
            .ok_or(PrepareError::Unavailable),
        StatusCode::NOT_FOUND => Ok(None),
        _ => Err(PrepareError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use axum::{
        Json, Router,
        extract::{Request, State},
        response::{IntoResponse, Response},
    };
    use tokio::net::TcpListener;

    use super::*;
    use crate::domain::reservations::{Inventory, SlotPool};

    #[tokio::test]
    async fn recovers_a_committed_create_and_rejects_a_foreign_workload() {
        let identity = RegistrationIdentity {
            id: "test-world",
            uid: "registration-uid",
            resource_version: "12",
        };
        let assignment = Reservation {
            slot_id: "slot-04".to_owned(),
            ipv4: "192.0.2.1".parse().unwrap(),
            port: 35770,
            listener_port: 35770,
            game_service_port: 35770,
            advertised_ipv4: "192.0.2.1".parse().unwrap(),
            route_revision: "sha256:fixture".to_owned(),
            playit: true,
        };
        let object = |api, kind, name, spec: Value| {
            json!({
                "apiVersion":api, "kind":kind, "metadata":{"name":name,"namespace":NAMESPACE,"labels":{
                    "app.kubernetes.io/name":"astroneer-game", "app.kubernetes.io/instance":"${SERVER_ID}",
                    REGISTRATION_LABEL:"${UID}"
                }}, "spec":spec
            })
        };
        let mut config = object("v1", "ConfigMap", "${SERVER_ID}-config", Value::Null);
        config.as_object_mut().unwrap().remove("spec");
        config["data"] = json!({"PUBLIC_IP":"${IPV4}","SERVER_PORT":"${PORT_TEXT}"});
        let template = Template {
            revision: "playit-v2-1".to_owned(),
            resources: [
                config,
                object(
                    "v1",
                    "Service",
                    "${SERVER_ID}-pods",
                    json!({"clusterIP":"None"}),
                ),
                object(
                    "v1",
                    "Service",
                    "${SERVER_ID}-game",
                    json!({"ports":[{"port":"${GAME_SERVICE_PORT}","targetPort":"${PORT}"}]}),
                ),
                object(
                    "v1",
                    "Service",
                    "${SERVER_ID}-checker",
                    json!({"ports":[{"port":8443}]}),
                ),
                object(
                    "apps/v1",
                    "StatefulSet",
                    "${SERVER_ID}",
                    json!({"replicas":0,"volumeClaimTemplates":[
                        {"metadata":{"name":"saved"},"spec":{"storageClassName":"local-path"}}
                    ]}),
                ),
            ],
        };
        let rendered = template.render(&identity, &assignment).unwrap();
        assert_eq!(rendered[2].expected["spec"]["ports"][0]["port"], 35770);
        assert_eq!(rendered[0].expected["data"]["SERVER_PORT"], "35770");
        let direct = Inventory::parse(include_str!("../../../tests/fixtures/reservations.json"))
            .unwrap()
            .confirmed(
                "contract-test",
                "84c0d959-a65d-40cd-bbc1-947991ebc532",
                &SlotPool::Legacy,
            )
            .unwrap()
            .unwrap();
        let rendered_direct = template.render(&identity, &direct).unwrap();
        assert_eq!(
            rendered_direct[2].expected["spec"]["ports"][0],
            json!({"port":8778,"targetPort":8777})
        );
        assert_eq!(rendered_direct[0].expected["data"]["SERVER_PORT"], "8777");
        let mut objects = HashMap::new();
        for item in &rendered[1..] {
            let mut found = item.expected.clone();
            found["metadata"]["uid"] = json!("object-uid");
            found["spec"]["serverDefault"] = json!(true);
            objects.insert(format!("{}/{}", item.collection, item.name), found);
        }
        objects.insert(format!("/api/v1/namespaces/{NAMESPACE}/configmaps/test-world-checker-ready"), json!({
            "apiVersion":"v1","kind":"ConfigMap","metadata":{
                "name":"test-world-checker-ready","namespace":NAMESPACE,"uid":"ready-uid"
            },"data":{"registrationUid":identity.uid,"secretName":"test-world-checker-health-tls",
                "dnsName":"test-world-checker.astro-servers.svc","notAfter":"2099-12-20T00:00:00Z"}
        }));
        let claim_path =
            format!("/api/v1/namespaces/{NAMESPACE}/persistentvolumeclaims/saved-test-world-0");
        let claim = json!({
            "apiVersion":"v1", "kind":"PersistentVolumeClaim", "metadata":{
                "name":"saved-test-world-0", "namespace":NAMESPACE, "uid":"claim-uid", "labels":{
                    "app.kubernetes.io/name":"astroneer-game", "app.kubernetes.io/instance":identity.id,
                    REGISTRATION_LABEL:identity.uid
                }
            }, "spec":{"storageClassName":"local-path","volumeName":"bound-pv"}, "status":{"phase":"Bound"}
        });
        objects.insert(claim_path.clone(), claim.clone());
        let state = Arc::new(Mutex::new(objects));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(mock_kube).with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await });
        let tmp = tempfile::tempdir().unwrap();
        let token = tmp.path().join("token");
        fs::write(&token, "fixture-token").unwrap();
        let client = KubernetesClient::mock_http(origin.parse().unwrap(), token);
        assert_eq!(
            template
                .prepare(&client, &identity, "playit-v2-1", &assignment)
                .await,
            Ok(())
        );
        assert_eq!(state.lock().unwrap()[&claim_path], claim);
        assert_eq!(
            template
                .prepare(&client, &identity, "playit-v2-1", &assignment)
                .await,
            Ok(())
        );
        let config_path = format!("/api/v1/namespaces/{NAMESPACE}/configmaps/test-world-config");
        state.lock().unwrap().get_mut(&config_path).unwrap()["metadata"]["labels"]
            [REGISTRATION_LABEL] = json!("foreign-uid");
        assert_eq!(
            template
                .prepare(&client, &identity, "playit-v2-1", &assignment)
                .await,
            Err(PrepareError::ResourceConflict)
        );
        task.abort();
    }

    async fn mock_kube(
        State(state): State<Arc<Mutex<HashMap<String, Value>>>>,
        req: Request,
    ) -> Response {
        let path = req.uri().path().to_owned();
        if req.method() == Method::GET {
            return state.lock().unwrap().get(&path).cloned().map_or_else(
                || StatusCode::NOT_FOUND.into_response(),
                |object| Json(object).into_response(),
            );
        }
        assert_eq!(req.method(), Method::POST);
        assert_eq!(path, format!("/api/v1/namespaces/{NAMESPACE}/configmaps"));
        let body = axum::body::to_bytes(req.into_body(), MAX_OBJECT_BYTES)
            .await
            .unwrap();
        let mut found: Value = serde_json::from_slice(&body).unwrap();
        found["metadata"]["uid"] = json!("config-uid");
        assert!(
            state
                .lock()
                .unwrap()
                .insert(format!("{path}/test-world-config"), found)
                .is_none()
        );
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    }
}

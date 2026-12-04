use std::{collections::BTreeMap, ops::Deref};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    builder::pod::container::ContainerBuilder,
    database_connections::{
        TemplatingMechanism,
        databases::{
            postgresql::{POSTGRES_JDBC_DRIVER_CLASS, PostgresqlConnection},
            redis::RedisConnection,
        },
        drivers::{
            celery::{CeleryDatabaseConnection, GenericCeleryDatabaseConnection},
            jdbc::{GenericJdbcDatabaseConnection, JdbcDatabaseConnection},
        },
    },
};

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum DummyJdbcConnection {
    Postgresql(PostgresqlConnection),
    #[allow(unused)]
    Generic(GenericJdbcDatabaseConnection),
}

impl Deref for DummyJdbcConnection {
    type Target = dyn JdbcDatabaseConnection;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Postgresql(p) => p,
            Self::Generic(g) => g,
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum DummyCeleryConnection {
    Postgresql(PostgresqlConnection),
    Redis(RedisConnection),
    #[allow(unused)]
    Generic(GenericCeleryDatabaseConnection),
}

impl Deref for DummyCeleryConnection {
    type Target = dyn CeleryDatabaseConnection;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Postgresql(p) => p,
            Self::Redis(r) => r,
            Self::Generic(g) => g,
        }
    }
}

#[test]
fn test_dummy_jdbc_database_usage() {
    // Set up test data
    let dummy_jdbc_connection = DummyJdbcConnection::Postgresql(PostgresqlConnection {
        host: "my-database".parse().expect("static host is always valid"),
        port: 1234,
        database: "my_schema".to_owned(),
        credentials_secret_name: "my-credentials".to_owned(),
        parameters: BTreeMap::new(),
    });
    // Apply actual config
    let jdbc_connection_details = dummy_jdbc_connection
        .jdbc_connection_details("persistence")
        .unwrap();
    let mut container_builder = ContainerBuilder::with_stackable_defaults("my-container").unwrap();
    jdbc_connection_details.add_to_container(&mut container_builder);
    let container = container_builder.build();

    assert_eq!(jdbc_connection_details.driver, POSTGRES_JDBC_DRIVER_CLASS);
    assert_eq!(
        jdbc_connection_details.connection_url.to_string(),
        "jdbc:postgresql://my-database:1234/my_schema"
    );
    assert_eq!(
        container
            .env
            .unwrap()
            .iter()
            .map(|env| &env.name)
            .collect::<Vec<_>>(),
        vec![
            "PERSISTENCE_DATABASE_USERNAME",
            "PERSISTENCE_DATABASE_PASSWORD"
        ]
    );
}

#[test]
fn test_dummy_celery_database_usage() {
    // Set up test data
    let dummy_celery_connection = DummyCeleryConnection::Generic(GenericCeleryDatabaseConnection {
        connection_url_secret_name: "my-celery-db".to_owned(),
    });
    // Apply actual config
    let celery_connection_details = dummy_celery_connection
        .celery_connection_details_with_templating(
            "worker_queue",
            &TemplatingMechanism::BashEnvSubstitution,
        );
    let mut container_builder = ContainerBuilder::with_stackable_defaults("my-container").unwrap();
    celery_connection_details.add_to_container(&mut container_builder);
    let container = container_builder.build();

    assert_eq!(
        celery_connection_details.url_template,
        "${WORKER_QUEUE_DATABASE_URL}"
    );
    assert_eq!(
        container
            .env
            .unwrap()
            .iter()
            .map(|env| &env.name)
            .collect::<Vec<_>>(),
        vec!["WORKER_QUEUE_DATABASE_URL"]
    );
}

//! The one way to run SQL that writes a table the product-conversation list
//! is read from. Each statement run here bumps the process-wide list-change
//! counter after it executes; the list stream re-reads the list when the
//! counter moves. The `list-writes-through-list-write` ast-grep rule rejects
//! such SQL anywhere else. Each method fails as the `sqlx` method it wraps.
#![allow(clippy::missing_errors_doc)]

use sqlx::sqlite::{Sqlite, SqliteArguments, SqliteQueryResult, SqliteRow};
use sqlx::{Encode, Executor, FromRow, SqlSafeStr, Type};
use std::sync::LazyLock;
use tokio::sync::watch;

static LIST_CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);

fn list_may_have_changed() {
    LIST_CHANGES.send_modify(|count| *count += 1);
}

/// A receiver whose value counts list writes run so far. Every write counted
/// at or below a value it reads has executed; the transaction it ran in may
/// still be open until [`crate::Database::settle_list_writes`] returns.
pub fn subscribe() -> watch::Receiver<u64> {
    LIST_CHANGES.subscribe()
}

/// Counts a list write without running one, for tests that need a write to
/// land at an exact point between two awaits.
#[cfg(any(test, feature = "test-support"))]
pub fn count_write_for_test() {
    list_may_have_changed();
}

/// Records the change even when the statement fails: a statement that fails
/// inside a transaction may follow one that succeeded, and an extra re-read
/// of an unchanged list costs only the read.
async fn counted<T>(result: impl std::future::Future<Output = T>) -> T {
    let result = result.await;
    list_may_have_changed();
    result
}

pub struct ListQuery<'q>(sqlx::query::Query<'q, Sqlite, SqliteArguments>);

pub fn query<'q>(sql: impl SqlSafeStr) -> ListQuery<'q> {
    ListQuery(sqlx::query(sql))
}

impl<'q> ListQuery<'q> {
    #[must_use]
    pub fn bind<'t, T: Encode<'t, Sqlite> + Type<Sqlite>>(self, value: T) -> Self {
        Self(self.0.bind(value))
    }

    pub async fn execute<'e, 'c: 'e, E>(self, executor: E) -> Result<SqliteQueryResult, sqlx::Error>
    where
        'q: 'e,
        E: Executor<'c, Database = Sqlite>,
    {
        counted(self.0.execute(executor)).await
    }

    pub async fn fetch_one<'e, 'c: 'e, E>(self, executor: E) -> Result<SqliteRow, sqlx::Error>
    where
        'q: 'e,
        E: Executor<'c, Database = Sqlite>,
    {
        counted(self.0.fetch_one(executor)).await
    }

    pub async fn fetch_optional<'e, 'c: 'e, E>(
        self,
        executor: E,
    ) -> Result<Option<SqliteRow>, sqlx::Error>
    where
        'q: 'e,
        E: Executor<'c, Database = Sqlite>,
    {
        counted(self.0.fetch_optional(executor)).await
    }

    pub async fn fetch_all<'e, 'c: 'e, E>(self, executor: E) -> Result<Vec<SqliteRow>, sqlx::Error>
    where
        'q: 'e,
        E: Executor<'c, Database = Sqlite>,
    {
        counted(self.0.fetch_all(executor)).await
    }
}

pub struct ListQueryScalar<'q, O>(sqlx::query::QueryScalar<'q, Sqlite, O, SqliteArguments>);

pub fn query_scalar<'q, O>(sql: impl SqlSafeStr) -> ListQueryScalar<'q, O>
where
    (O,): for<'r> FromRow<'r, SqliteRow>,
{
    ListQueryScalar(sqlx::query_scalar(sql))
}

impl<'q, O> ListQueryScalar<'q, O>
where
    O: Send + Unpin,
    (O,): for<'r> FromRow<'r, SqliteRow>,
{
    #[must_use]
    pub fn bind<T: 'q + Encode<'q, Sqlite> + Type<Sqlite>>(self, value: T) -> Self {
        Self(self.0.bind(value))
    }

    pub async fn fetch_one<'e, 'c: 'e, E>(self, executor: E) -> Result<O, sqlx::Error>
    where
        'q: 'e,
        O: 'e,
        E: 'e + Executor<'c, Database = Sqlite>,
    {
        counted(self.0.fetch_one(executor)).await
    }

    pub async fn fetch_optional<'e, 'c: 'e, E>(self, executor: E) -> Result<Option<O>, sqlx::Error>
    where
        'q: 'e,
        O: 'e,
        E: 'e + Executor<'c, Database = Sqlite>,
    {
        counted(self.0.fetch_optional(executor)).await
    }

    pub async fn fetch_all<'e, 'c: 'e, E>(self, executor: E) -> Result<Vec<O>, sqlx::Error>
    where
        'q: 'e,
        O: 'e,
        E: 'e + Executor<'c, Database = Sqlite>,
    {
        counted(self.0.fetch_all(executor)).await
    }
}

pub struct ListQueryBuilder(sqlx::QueryBuilder<Sqlite>);

pub fn query_builder(init: impl Into<String>) -> ListQueryBuilder {
    ListQueryBuilder(sqlx::QueryBuilder::new(init))
}

impl ListQueryBuilder {
    pub fn push(&mut self, sql: impl std::fmt::Display) -> &mut Self {
        self.0.push(sql);
        self
    }

    pub fn push_bind<'t, T>(&mut self, value: T) -> &mut Self
    where
        T: Encode<'t, Sqlite> + Type<Sqlite>,
    {
        self.0.push_bind(value);
        self
    }

    pub fn separated<Sep: std::fmt::Display>(
        &mut self,
        separator: Sep,
    ) -> sqlx::query_builder::Separated<'_, Sqlite, Sep> {
        self.0.separated(separator)
    }

    pub async fn execute<'c, E>(&mut self, executor: E) -> Result<SqliteQueryResult, sqlx::Error>
    where
        E: Executor<'c, Database = Sqlite>,
    {
        counted(self.0.build().execute(executor)).await
    }
}

/// Records the name of every table that statements prepared on the database's
/// connection read, from [`crate::Database::record_tables_read`] until
/// [`TablesRead::finish`]. For a database with one pooled connection, such as
/// [`crate::Database::open_in_memory`].
#[cfg(any(test, feature = "test-support"))]
pub struct TablesRead {
    db: crate::Database,
    tables: Option<Box<std::sync::Mutex<std::collections::BTreeSet<String>>>>,
}

#[cfg(any(test, feature = "test-support"))]
unsafe extern "C" fn record_table_read(
    tables: *mut std::ffi::c_void,
    action: std::ffi::c_int,
    table: *const std::ffi::c_char,
    _column: *const std::ffi::c_char,
    _database: *const std::ffi::c_char,
    _trigger: *const std::ffi::c_char,
) -> std::ffi::c_int {
    if action == libsqlite3_sys::SQLITE_READ && !table.is_null() {
        // SAFETY: `tables` is the boxed set `TablesRead` keeps alive until the
        // authorizer is removed, and `table` is a NUL-terminated name SQLite
        // owns for this call.
        let (tables, table) = unsafe {
            (
                &*tables.cast::<std::sync::Mutex<std::collections::BTreeSet<String>>>(),
                std::ffi::CStr::from_ptr(table),
            )
        };
        tables
            .lock()
            .expect("tables-read mutex")
            .insert(table.to_string_lossy().into_owned());
    }
    libsqlite3_sys::SQLITE_OK
}

#[cfg(any(test, feature = "test-support"))]
impl crate::Database {
    /// # Panics
    /// When the pool has more than one connection, or `SQLite` refuses the
    /// authorizer.
    pub async fn record_tables_read(&self) -> TablesRead {
        use sqlx::Connection as _;
        assert_eq!(self.pool.options().get_max_connections(), 1);
        let tables = Box::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let mut connection = self.pool.acquire().await.expect("connection");
        connection
            .clear_cached_statements()
            .await
            .expect("clear statements");
        let mut handle = connection.lock_handle().await.expect("handle");
        // SAFETY: the box outlives the authorizer: `finish` removes it before
        // dropping the box, and dropping `TablesRead` without `finish` leaks it.
        let installed = unsafe {
            libsqlite3_sys::sqlite3_set_authorizer(
                handle.as_raw_handle().as_ptr(),
                Some(record_table_read),
                std::ptr::from_ref(tables.as_ref()).cast_mut().cast(),
            )
        };
        assert_eq!(installed, libsqlite3_sys::SQLITE_OK);
        TablesRead {
            db: self.clone(),
            tables: Some(tables),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TablesRead {
    /// # Panics
    /// When the connection cannot be acquired.
    pub async fn finish(mut self) -> std::collections::BTreeSet<String> {
        let mut connection = self.db.pool.acquire().await.expect("connection");
        let mut handle = connection.lock_handle().await.expect("handle");
        // SAFETY: removing the authorizer on the connection it was set on.
        unsafe {
            libsqlite3_sys::sqlite3_set_authorizer(
                handle.as_raw_handle().as_ptr(),
                None,
                std::ptr::null_mut(),
            );
        }
        let tables = self.tables.take().expect("tables");
        tables.into_inner().expect("tables-read mutex")
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TablesRead {
    fn drop(&mut self) {
        if let Some(tables) = self.tables.take() {
            Box::leak(tables);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_list_write_form_counts_and_settle_waits_for_open_writes() {
        let db = crate::Database::open_in_memory().await.unwrap();
        db.create_conversation("counted", "counted", "/tmp", true, None, None)
            .await
            .unwrap();
        let mut changes = subscribe();
        let before = *changes.borrow_and_update();

        query("UPDATE conversations SET title = 'a' WHERE id = ?1")
            .bind("counted")
            .execute(db.pool())
            .await
            .unwrap();
        let title: String =
            query_scalar("UPDATE conversations SET title = 'b' WHERE id = ?1 RETURNING title")
                .bind("counted")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(title, "b");
        query_builder("UPDATE conversations SET title = ")
            .push_bind("c")
            .push(" WHERE id = ")
            .push_bind("counted")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(*changes.borrow_and_update() >= before + 3);

        // A write counted inside an open transaction is visible once settled.
        let mut tx = db.pool().begin().await.unwrap();
        query("UPDATE conversations SET title = 'd' WHERE id = ?1")
            .bind("counted")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(changes.has_changed().unwrap());
        let settled = tokio::spawn({
            let db = db.clone();
            async move { db.settle_list_writes().await }
        });
        tokio::task::yield_now().await;
        assert!(!settled.is_finished(), "settling waits for the open write");
        tx.commit().await.unwrap();
        settled.await.unwrap().unwrap();
        let title: String =
            sqlx::query_scalar("SELECT title FROM conversations WHERE id = 'counted'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(title, "d");
    }
}

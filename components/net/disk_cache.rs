/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use log::error;
use malloc_size_of_derive::MallocSizeOf;
use rusqlite::Row;
use sea_query::{
    ColumnDef, Expr, ExprTrait, Iden, OnConflict, Order, Query, SqliteQueryBuilder, Table,
};
use sea_query_rusqlite::RusqliteBinder;
use servo_config::pref;
use servo_url::ServoUrl;
use tokio::sync::{Mutex as TokioMutex, RwLock as TokioRwLock};

use crate::http_cache::{CacheEntry, CacheKey, CachedResource};

#[derive(MallocSizeOf)]
pub(crate) struct DiskCacheMetadata {
    key: CacheKey,
    /// The size of the serialization or the exact size from the cache metadata.
    size: usize,
}

impl From<&Row<'_>> for DiskCacheMetadata {
    fn from(row: &Row) -> Self {
        let s: String = row.get_unwrap("key");
        Self {
            key: CacheKey::from_url(ServoUrl::parse(&s).unwrap()),
            size: row.get_unwrap("size"),
        }
    }
}

/// The inner part of a `DiskCache`. This data structure stores the state of the cache, so if other
/// instances share the same underlying SQLite database, care must be taken to ensure consistency.
#[derive(MallocSizeOf)]
struct DiskCacheInner {
    entries: VecDeque<DiskCacheMetadata>,
    size: usize,
    #[ignore_malloc_size_of = "Find a better way"]
    db: rusqlite::Connection,
}

#[derive(MallocSizeOf)]
/// A struct representing the disk cache.
pub struct DiskCache {
    path: PathBuf,
    max_size: usize,
    // the non constant data.
    inner: TokioMutex<DiskCacheInner>,
}

/// Identifications for sea_query of the cache table.
enum DiskCacheTable {
    Table,
    Key,
    Data,
    Size,
    InsertionTimestamp,
}

// Mapping between Enum variant and its corresponding string value
impl Iden for DiskCacheTable {
    fn unquoted(&self) -> &str {
        match self {
            DiskCacheTable::Table => "disk_cache",
            DiskCacheTable::Key => "key",
            DiskCacheTable::Data => "data",
            DiskCacheTable::Size => "size",
            DiskCacheTable::InsertionTimestamp => "insertion_timestamp",
        }
    }
}

impl DiskCache {
    /// Try to create a new [`DiskCache`], returning `None` if this fails. This creates the SQLite
    /// table in the cache file if it does not exist and starts a database connection.
    pub(crate) fn new(cache_directory: PathBuf) -> Option<Arc<DiskCache>> {
        let disk_cache_path = cache_directory.join("cache.sqlite3");
        let Ok(max_disk_cache_size) = pref!(network_http_disk_cache_size).try_into() else {
            return None;
        };

        let Ok(database) = rusqlite::Connection::open(&disk_cache_path) else {
            error!("Could not open disk cache database");
            return None;
        };

        let _ = database.execute("PRAGMA journal_mode = WAL;", ());
        let query = Table::create()
            .table(DiskCacheTable::Table)
            .if_not_exists()
            .col(
                ColumnDef::new(DiskCacheTable::Key)
                    .text()
                    .not_null()
                    .primary_key(),
            )
            .col(ColumnDef::new(DiskCacheTable::Data).blob().not_null())
            .col(ColumnDef::new(DiskCacheTable::Size).integer().not_null())
            .col(
                ColumnDef::new(DiskCacheTable::InsertionTimestamp)
                    .integer()
                    .not_null(),
            )
            .build(SqliteQueryBuilder);
        if let Err(e) = database.execute(query.as_str(), ()) {
            error!("Could not create table. DB Error {:?}", e);
            return None;
        }

        let (query, values) = Query::select()
            .columns([DiskCacheTable::Key, DiskCacheTable::Size])
            .from(DiskCacheTable::Table)
            .order_by(DiskCacheTable::InsertionTimestamp, Order::Asc)
            .build_rusqlite(SqliteQueryBuilder);

        let (entries, size) = {
            let Ok(mut st) = database.prepare(query.as_str()) else {
                error!("Could not get disk data");
                return None;
            };
            let entries = st
                .query_map(&*values.as_params(), |row| Ok(DiskCacheMetadata::from(row)))
                .unwrap()
                .map(|entry| entry.unwrap())
                .collect::<VecDeque<_>>();

            let size = entries.iter().map(|entry| entry.size).sum();
            (entries, size)
        };
        let inner = DiskCacheInner {
            entries,
            size,
            db: database,
        };
        Some(Arc::new(DiskCache {
            inner: TokioMutex::new(inner),
            path: disk_cache_path,
            max_size: max_disk_cache_size,
        }))
    }

    /// Restores a cache entry from the disk if it exists.
    /// Deletes the entry from the disk cache
    #[servo_tracing::instrument(skip(self))]
    pub(crate) async fn get(&self, key: CacheKey) -> Option<Arc<TokioRwLock<Vec<CachedResource>>>> {
        let bytes = {
            // we lock the metadata before we update the sqlite database so that
            // the database and metadata are consistent when this lock is released.
            let mut inner = self.inner.lock().await;
            let bytes = {
                let _span = profile_traits::trace_span!("query disk cache").entered();
                let (query, query_values) = Query::select()
                    .columns([DiskCacheTable::Data])
                    .from(DiskCacheTable::Table)
                    .and_where(Expr::col(DiskCacheTable::Key).eq(key.as_ref()))
                    .build_rusqlite(SqliteQueryBuilder);
                let (delete, delete_values) = Query::delete()
                    .from_table(DiskCacheTable::Table)
                    .and_where(Expr::col(DiskCacheTable::Key).eq(key.as_ref()))
                    .build_rusqlite(SqliteQueryBuilder);

                let mut st = inner.db.prepare(query.as_str()).ok()?;
                let data: Vec<u8> = st
                    .query_one(&*query_values.as_params(), |row| Ok(row.get_unwrap("data")))
                    .ok()?;

                if inner
                    .db
                    .execute(delete.as_str(), &*delete_values.as_params())
                    .is_err()
                {
                    error!("Could not delete cached data from disk");
                    return None;
                }

                data
            };

            // Update the metadata and the cached size.
            if let Some(entry_index) = inner
                .entries
                .iter()
                .position(|metadata| metadata.key == key)
            {
                let removed = inner.entries.remove(entry_index).unwrap();
                inner.size = inner.size.saturating_sub(removed.size);
            }
            bytes
        };
        let _span = profile_traits::trace_span!("deserialize cache request").entered();
        let Ok(value) = postcard::from_bytes(&bytes) else {
            error!("Could not deserialize cached resource");
            return None;
        };
        let deserialized_vec_cached_response = Arc::new(TokioRwLock::new(value));

        Some(deserialized_vec_cached_response)
    }

    /// Stores a [`CacheEntry`]` to disk.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) async fn store(&self, key: CacheKey, entry: CacheEntry) {
        let entry = entry.read().await;
        let data_to_serialize: Vec<&CachedResource> = entry
            .iter()
            .filter(|cached_resource| cached_resource.is_done())
            .collect();
        let Ok(data) = postcard::to_stdvec(&*data_to_serialize) else {
            error!("Could not deserialize value");
            return;
        };

        {
            let mut inner = self.inner.lock().await;
            let data_size = data.len();

            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let (query, params) = Query::insert()
                .into_table(DiskCacheTable::Table)
                .columns([
                    DiskCacheTable::Key,
                    DiskCacheTable::Data,
                    DiskCacheTable::Size,
                    DiskCacheTable::InsertionTimestamp,
                ])
                .on_conflict(
                    OnConflict::column(DiskCacheTable::Key)
                        .update_columns([
                            DiskCacheTable::Data,
                            DiskCacheTable::Data,
                            DiskCacheTable::Size,
                            DiskCacheTable::InsertionTimestamp,
                        ])
                        .to_owned(),
                )
                .values_panic([
                    key.as_ref().into(),
                    data.into(),
                    (data_size as u32).into(),
                    timestamp.into(),
                ])
                .build_rusqlite(SqliteQueryBuilder);

            if let Err(e) = inner.db.execute(query.as_str(), &*params.as_params()) {
                error!("Could not insert cache data. Error {}", e);
                return;
            }
            if let Some(index) = inner
                .entries
                .iter()
                .position(|metadata| metadata.key == key)
            {
                let old = inner.entries.remove(index).unwrap();
                inner.size = inner.size.saturating_sub(old.size);
            }
            inner.entries.push_back(DiskCacheMetadata {
                key,
                size: data_size,
            });
            inner.size += data_size;
        }
        self.delete_until_cache_size().await;
    }

    /// Deletes data from the cache until the size is <= max_size
    #[servo_tracing::instrument(skip(self))]
    async fn delete_until_cache_size(&self) {
        let mut inner = self.inner.lock().await;
        let mut keys_to_delete = vec![];
        while self.max_size < inner.size {
            if let Some(metadata) = inner.entries.pop_front() {
                keys_to_delete.push(metadata.key);
                inner.size -= metadata.size;
            } else {
                break;
            }
        }

        let keys_ref = keys_to_delete.iter().map(|key| key.as_ref());
        let (query, values) = Query::delete()
            .from_table(DiskCacheTable::Table)
            .and_where(Expr::col(DiskCacheTable::Key).is_in(keys_ref))
            .build_rusqlite(SqliteQueryBuilder);

        if inner
            .db
            .execute(query.as_str(), &*values.as_params())
            .is_err()
        {
            error!("Could not delete old disk cache entries");
        }
    }

    /// Clears the disk cache.
    /// Should only be called in sync context and will panic.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) fn clear(&self) {
        let mut inner = self.inner.blocking_lock();
        let (query, params) = Query::delete()
            .from_table(DiskCacheTable::Table)
            .build_rusqlite(SqliteQueryBuilder);
        if inner
            .db
            .execute(query.as_str(), &*params.as_params())
            .is_err()
        {
            error!("Could not clear disk cache");
        }
        inner.entries.clear();
        inner.size = 0;
    }

    #[cfg(feature = "test-util")]
    pub fn keys_in_database(&self) -> Vec<CacheKey> {
        use url::Url;

        let (query, params) = Query::select()
            .columns([DiskCacheTable::Key])
            .from(DiskCacheTable::Table)
            .build_rusqlite(SqliteQueryBuilder);
        let inner = self.inner.blocking_lock();
        let mut statement = inner.db.prepare(query.as_str()).unwrap();
        statement
            .query_map(&*params.as_params(), |row| Ok(row.get_unwrap("key")))
            .unwrap()
            .flatten()
            .flat_map(|string: String| Url::parse(&string))
            .map(|url| CacheKey::from_url(ServoUrl::from_url(url)))
            .collect()
    }
}

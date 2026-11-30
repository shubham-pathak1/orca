use rusqlite::Connection;
use std::collections::BTreeMap;

#[derive(serde::Serialize, Debug)]
pub struct ArtistEntry {
    pub name: String,
    pub song_count: i64,
    pub artwork: Option<String>,
    pub artwork_thumb: Option<String>,
    pub song_artwork: Option<String>,
    pub song_artwork_thumb: Option<String>,
    pub song_artwork_preview: Option<String>,
}

#[derive(serde::Serialize, Debug)]
pub struct AlbumEntry {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub song_count: i64,
    pub duration: i64,
    pub year: Option<i32>,
    pub artwork: Option<String>,
    pub artwork_thumb: Option<String>,
}

#[derive(serde::Serialize, Debug)]
pub struct GenreEntry {
    pub name: String,
    pub song_count: i64,
    pub song_artwork: Option<String>,
    pub song_artwork_thumb: Option<String>,
}

pub fn get_artists(conn: &Connection) -> Result<Vec<ArtistEntry>, String> {
    super::refresh_artist_index(conn)?;
    let mut statement = conn
        .prepare(
            "SELECT MIN(pa.name),COUNT(*),
                (SELECT COALESCE(NULLIF(NULLIF(s.artwork_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(awa.artwork_path,'DELETED'),'')) AS cover
                 FROM song_primary_artists p CROSS JOIN active_songs s ON s.id=p.song_id
                 LEFT JOIN album_artworks awa ON awa.album_key=album_artwork_key(s.album_artist,s.album)
                 WHERE p.name=pa.name COLLATE NOCASE AND cover IS NOT NULL ORDER BY p.song_id LIMIT 1),
                (SELECT COALESCE(NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_url,'DELETED'),''),NULLIF(NULLIF(awa.artwork_thumb_path,'DELETED'),'')) AS cover
                 FROM song_primary_artists p CROSS JOIN active_songs s ON s.id=p.song_id
                 LEFT JOIN album_artworks awa ON awa.album_key=album_artwork_key(s.album_artist,s.album)
                 WHERE p.name=pa.name COLLATE NOCASE AND cover IS NOT NULL ORDER BY p.song_id LIMIT 1),
                (SELECT COALESCE(NULLIF(NULLIF(s.artwork_preview_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_url,'DELETED'),''),NULLIF(NULLIF(s.artwork_thumb_url,'DELETED'),''),NULLIF(NULLIF(awa.artwork_path,'DELETED'),'')) AS cover
                 FROM song_primary_artists p CROSS JOIN active_songs s ON s.id=p.song_id
                 LEFT JOIN album_artworks awa ON awa.album_key=album_artwork_key(s.album_artist,s.album)
                 WHERE p.name=pa.name COLLATE NOCASE AND cover IS NOT NULL ORDER BY p.song_id LIMIT 1)
             FROM song_primary_artists pa CROSS JOIN active_songs s ON s.id=pa.song_id
             GROUP BY pa.name COLLATE NOCASE",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(|error| error.to_string())?;
    let mut artists = BTreeMap::new();
    for row in rows {
        let (name, count, cover, thumb, preview) = row.map_err(|error| error.to_string())?;
        artists.insert(
            name.to_ascii_lowercase(),
            (
                ArtistEntry {
                    name,
                    song_count: count,
                    artwork: None,
                    artwork_thumb: None,
                    song_artwork: cover,
                    song_artwork_thumb: thumb,
                    song_artwork_preview: preview,
                },
                false,
            ),
        );
    }
    let mut artwork = conn
        .prepare("SELECT artist_name, NULLIF(NULLIF(artwork_path,'DELETED'),''), NULLIF(NULLIF(artwork_thumb_path,'DELETED'),'') FROM artist_artworks ORDER BY artist_name DESC")
        .map_err(|error| error.to_string())?;
    let covers = artwork
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|error| error.to_string())?;
    for cover in covers {
        let (name, full, thumb) = cover.map_err(|error| error.to_string())?;
        if let Some((entry, selected)) = artists.get_mut(&name.to_ascii_lowercase()) {
            if !*selected || name == entry.name {
                entry.artwork = full;
                entry.artwork_thumb = thumb;
                *selected = true;
            }
        }
    }
    let mut artists: Vec<_> = artists.into_values().map(|(entry, _)| entry).collect();
    artists.sort_by_key(|artist| artist.name.to_lowercase());
    Ok(artists)
}

pub fn get_albums(conn: &Connection) -> Result<Vec<AlbumEntry>, String> {
    query_albums(conn, "", &[])
}

/// Read a single album or related albums without aggregating the whole library.
pub fn get_album_collection(
    conn: &Connection,
    title: Option<&str>,
    artist: &str,
) -> Result<Vec<AlbumEntry>, String> {
    if let Some(title) = title {
        query_albums(
            conn,
            "WHERE s.album=?1 AND s.album_artist=?2",
            &[&title, &artist],
        )
    } else {
        query_albums(conn, "WHERE s.album_artist=?1", &[&artist])
    }
}

fn query_albums(
    conn: &Connection,
    filter: &str,
    parameters: &[&dyn rusqlite::ToSql],
) -> Result<Vec<AlbumEntry>, String> {
    let cover = |column: &str| {
        format!("(SELECT c.{column} FROM active_songs c WHERE c.album=s.album AND c.album_artist=s.album_artist AND NULLIF(NULLIF(c.{column},'DELETED'),'') IS NOT NULL ORDER BY c.disc_number,c.track_number,c.id LIMIT 1)")
    };
    let preview = cover("artwork_preview_url");
    let original = cover("artwork_url");
    let thumb = cover("artwork_thumb_url");
    let mut statement = conn
        .prepare(
            &format!("SELECT album_artwork_key(s.album_artist,s.album) AS key, s.album, s.album_artist, s.song_count, s.duration,
                    COALESCE(NULLIF(NULLIF(awa.artwork_path,'DELETED'),''),{preview},{original},{thumb}),
                    COALESCE(NULLIF(NULLIF(awa.artwork_thumb_path,'DELETED'),''),{thumb},{preview},{original}),s.year
             FROM (SELECT album_artist,album,COUNT(*) AS song_count,SUM(duration) AS duration,MIN(CASE WHEN year>0 THEN year END) AS year FROM active_songs s
                   {filter} GROUP BY album_artist,album) s
             LEFT JOIN album_artworks awa ON (album_artwork_key(s.album_artist,s.album)) = awa.album_key
             ORDER BY s.album COLLATE NOCASE ASC"),
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(parameters, |row| {
            Ok(AlbumEntry {
                key: row.get(0)?,
                title: row.get(1)?,
                artist: row.get(2)?,
                song_count: row.get(3)?,
                duration: row.get(4)?,
                year: row.get(7)?,
                artwork: row.get(5)?,
                artwork_thumb: row.get(6)?,
            })
        })
        .map_err(|error| error.to_string())?;

    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

pub fn get_genres(conn: &Connection) -> Result<Vec<GenreEntry>, String> {
    let mut statement = conn
        .prepare(
            "SELECT genre, COUNT(*),
                    (SELECT COALESCE(s2.artwork_preview_url, NULLIF(awa.artwork_path, 'DELETED'))
                     FROM active_songs s2
                     LEFT JOIN album_artworks awa ON awa.album_key = album_artwork_key(s2.album_artist,s2.album)
                     WHERE s2.genre = s.genre
                       AND COALESCE(s2.artwork_preview_url, NULLIF(awa.artwork_path, 'DELETED')) IS NOT NULL
                     LIMIT 1),
                    (SELECT COALESCE(NULLIF(NULLIF(s2.artwork_thumb_url,'DELETED'),''), NULLIF(NULLIF(s2.artwork_preview_url,'DELETED'),''), NULLIF(NULLIF(s2.artwork_url,'DELETED'),''), NULLIF(NULLIF(awa.artwork_thumb_path,'DELETED'),''))
                     FROM active_songs s2
                     LEFT JOIN album_artworks awa ON awa.album_key = album_artwork_key(s2.album_artist,s2.album)
                     WHERE s2.genre = s.genre
                       AND COALESCE(NULLIF(NULLIF(s2.artwork_thumb_url,'DELETED'),''), NULLIF(NULLIF(s2.artwork_preview_url,'DELETED'),''), NULLIF(NULLIF(s2.artwork_url,'DELETED'),''), NULLIF(NULLIF(awa.artwork_thumb_path,'DELETED'),'')) IS NOT NULL
                     LIMIT 1)
             FROM active_songs s
             WHERE genre IS NOT NULL AND genre != ''
             GROUP BY genre
             ORDER BY genre COLLATE NOCASE ASC",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok(GenreEntry {
                name: row.get(0)?,
                song_count: row.get(1)?,
                song_artwork: row.get(2)?,
                song_artwork_thumb: row.get(3)?,
            })
        })
        .map_err(|error| error.to_string())?;

    rows.map(|row| row.map_err(|error| error.to_string()))
        .collect()
}

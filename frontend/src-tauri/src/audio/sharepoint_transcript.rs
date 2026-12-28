//! Read the transcript Teams made of a meeting, for a meeting Teams has no
//! recap for. SharePoint keeps it with the recording's file and serves it from
//! `media/transcripts`, the call its own video player makes. yt-dlp does not
//! read that track, so [`super::url_import::fetch_transcript`] cannot find it.
//!
//! Microsoft does not document these calls. Every shape seen in the wild is
//! accepted, and anything else ends in an error, never in a partial transcript.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::time::Duration;
use tauri::{AppHandle, Runtime};
use url::Url;

use super::sharepoint_sync::{
    build_cookie_header, fetch_media_bytes, player_page_url, site_collection_url, sp_client, sp_get_json, FetchOutcome,
};
use super::vtt::{merge_cues, parse_timestamp, parse_timing, parse_vtt, TranscriptCue};

/// What a transcript that came as JSON is kept as.
pub(crate) const JSON_FILE_NAME: &str = "teams-transcript.json";

/// How long SharePoint may take over one answer.
const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// A transcript as it was read.
#[derive(Debug)]
pub(crate) struct FetchedTranscript {
    pub cues: Vec<TranscriptCue>,
    /// The file SharePoint sent, kept in the meeting's folder.
    pub raw: String,
    pub file_name: &'static str,
}

/// The file of a meeting on SharePoint, as its recap link names it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MeetingFile {
    /// Without the query, as a SharePoint scan lists the file.
    pub url: Url,
    drive_id: String,
    item_id: String,
}

impl MeetingFile {
    /// `None` when the link does not say where the file is.
    pub(crate) fn from_recap_link(link: &Url) -> Option<Self> {
        let param = |name: &str| {
            link.query_pairs()
                .find(|(key, value)| key == name && !value.trim().is_empty())
                .map(|(_, value)| value.trim().to_owned())
        };
        let mut url = Url::parse(&param("fileUrl")?).ok().filter(|url| url.scheme() == "https")?;
        url.set_query(None);
        url.set_fragment(None);
        Some(Self { url, drive_id: param("driveId")?, item_id: param("driveItemId")? })
    }

    /// `<site>/_api/v2.1/drives/<drive>/items/<item>`. The file's own site comes
    /// first: a file shared from a colleague's OneDrive may give no access to
    /// the host's root.
    fn api_urls(&self) -> Vec<Url> {
        let site = site_collection_url(&self.url);
        let mut root = site.clone();
        root.set_path("/");
        let mut bases = vec![site, root];
        bases.dedup();
        for base in &mut bases {
            if let Ok(mut path) = base.path_segments_mut() {
                path.pop_if_empty()
                    .extend(["_api", "v2.1", "drives", &self.drive_id, "items", &self.item_id]);
            }
        }
        bases
    }
}

fn below(item: &Url, segments: &[&str]) -> Url {
    let mut url = item.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.extend(segments);
    }
    url
}

fn as_json(url: &Url) -> Url {
    let mut url = url.clone();
    url.query_pairs_mut().append_pair("format", "json");
    url
}

/// One entry of `media/transcripts`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Track {
    id: Option<String>,
    is_default: Option<bool>,
    temporary_download_url: Option<String>,
}

/// The transcripts in an answer: under `media.transcripts` when the file was
/// asked for with them, under `value` when they were listed. `None` when the
/// answer has neither or lists something else, so it says nothing about them.
fn tracks_in(answer: &serde_json::Value) -> Option<Vec<Track>> {
    let list = answer.pointer("/media/transcripts").or_else(|| answer.get("value"))?.as_array()?;
    list.iter().map(|track| serde_json::from_value(track.clone()).ok()).collect()
}

/// Reads transcripts for one sync. It signs in once per SharePoint host.
pub(crate) struct TranscriptFetcher<'a, R: Runtime> {
    app: &'a AppHandle<R>,
    /// The `Cookie:` header per host, or why there is none. Never logged.
    sessions: HashMap<String, Result<String, String>>,
}

impl<'a, R: Runtime> TranscriptFetcher<'a, R> {
    pub(crate) fn new(app: &'a AppHandle<R>) -> Self {
        Self { app, sessions: HashMap::new() }
    }

    /// The transcript of `file`, or `None` when SharePoint holds none. Takes
    /// `AUTH_FLOW_LOCK` to sign in, so no Teams window may be open.
    pub(crate) async fn fetch(&mut self, file: &MeetingFile) -> Result<Option<FetchedTranscript>> {
        let host = file.url.host_str().unwrap_or_default().to_ascii_lowercase();
        if !self.sessions.contains_key(&host) {
            let session = self.sign_in(file, &host).await.map_err(|e| format!("{e:#}"));
            self.sessions.insert(host.clone(), session);
        }
        match &self.sessions[&host] {
            Ok(cookies) => fetch_with(file, cookies).await,
            Err(error) => Err(anyhow!("{error}")),
        }
    }

    async fn sign_in(&self, file: &MeetingFile, host: &str) -> Result<String> {
        let auth = super::sharepoint::ensure_multi_host_auth(self.app, &player_page_url(&file.url), &[], |_| {}).await?;
        auth.host_cookies
            .get(host)
            .filter(|cookies| !cookies.is_empty())
            .map(|cookies| build_cookie_header(cookies))
            .ok_or_else(|| anyhow!("SharePoint sign-in gave no session for {host}"))
    }
}

async fn fetch_with(file: &MeetingFile, cookies: &str) -> Result<Option<FetchedTranscript>> {
    let client = sp_client()?;
    let Some((item, track)) = find_track(&client, file, cookies).await? else {
        return Ok(None);
    };
    read_track(&client, &item, &track, cookies).await.map(Some)
}

/// The file's transcript and the API address it was found under, or `None`
/// when SharePoint answered and listed none.
async fn find_track(client: &reqwest::Client, file: &MeetingFile, cookies: &str) -> Result<Option<(Url, Track)>> {
    let mut answered = false;
    let mut first_error = None;
    for item in file.api_urls() {
        let mut expanded = item.clone();
        expanded.set_query(Some("$expand=media/transcripts"));
        for url in [expanded, below(&item, &["media", "transcripts"])] {
            let answer = tokio::time::timeout(ANSWER_WAIT, sp_get_json(client, url.as_str(), cookies))
                .await
                .unwrap_or_else(|_| Err(anyhow!("SharePoint did not answer within {} s", ANSWER_WAIT.as_secs())));
            match answer.map(|answer| tracks_in(&answer)) {
                Ok(Some(tracks)) => {
                    answered = true;
                    let default = tracks.iter().position(|track| track.is_default == Some(true)).unwrap_or(0);
                    if let Some(track) = tracks.into_iter().nth(default) {
                        return Ok(Some((item, track)));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
    }
    if answered {
        return Ok(None);
    }
    let error = first_error.unwrap_or_else(|| anyhow!("its answer has an unknown format"));
    Err(error.context("SharePoint did not list the transcripts"))
}

/// Download a transcript. The link SharePoint gives for it comes first, then
/// the address its player reads, which also works where downloads are off. Both
/// are asked for JSON, which always names the speakers, before WebVTT.
async fn read_track(client: &reqwest::Client, item: &Url, track: &Track, cookies: &str) -> Result<FetchedTranscript> {
    let given = track.temporary_download_url.as_deref().and_then(|url| Url::parse(url).ok());
    let played = track.id.as_deref().map(|id| below(item, &["media", "transcripts", id, "streamContent"]));
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut reason = "SharePoint gave no address for it".to_owned();
    for address in [given, played].into_iter().flatten() {
        // The session belongs to the file's host. The link may lead elsewhere,
        // and then carries its own token.
        let own_host = address.origin() == item.origin();
        for url in [as_json(&address), address.clone()] {
            let header = if own_host { cookies } else { "" };
            let response = match fetch_media_bytes(client, &url, header, &cancel, ANSWER_WAIT).await {
                FetchOutcome::Bytes(response) => response,
                FetchOutcome::TryNext(why) | FetchOutcome::Denied(why) => {
                    reason = why;
                    continue;
                }
                // Its source can hold the address with its token, so only the
                // outer message is kept.
                FetchOutcome::Fatal(error) => {
                    reason = error.to_string();
                    continue;
                }
            };
            let body = match tokio::time::timeout(ANSWER_WAIT, response.bytes()).await {
                Ok(Ok(body)) => String::from_utf8_lossy(&body).into_owned(),
                _ => {
                    reason = "the download broke off".to_owned();
                    continue;
                }
            };
            match parse_transcript(body) {
                Ok(transcript) => return Ok(transcript),
                Err(error) => reason = error.to_string(),
            }
        }
    }
    Err(anyhow!("SharePoint lists a transcript, but it could not be read: {reason}"))
}

#[derive(Deserialize)]
struct JsonTranscript {
    entries: Vec<JsonEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonEntry {
    text: String,
    #[serde(default)]
    speaker_display_name: Option<String>,
    start_offset: String,
    end_offset: String,
}

/// Read either format a transcript comes in, by its content.
fn parse_transcript(raw: String) -> Result<FetchedTranscript> {
    let content = raw.trim_start_matches('\u{feff}').trim_start();
    let (cues, file_name) = if content.starts_with('{') {
        (parse_json(content)?, JSON_FILE_NAME)
    } else {
        // The parser skips a cue whose time it cannot read, for files people
        // import by hand. Nobody would notice the gap here.
        if content.lines().any(|line| line.contains("-->") && parse_timing(line).is_none()) {
            return Err(anyhow!("the transcript has a time in an unknown format"));
        }
        (parse_vtt(content).map_err(|e| anyhow!(e))?, "transcript.vtt")
    };
    if cues.is_empty() {
        return Err(anyhow!("the transcript has no text"));
    }
    Ok(FetchedTranscript { cues: merge_cues(cues), raw, file_name })
}

fn parse_json(content: &str) -> Result<Vec<TranscriptCue>> {
    let transcript: JsonTranscript = serde_json::from_str(content).context("the transcript is not in a known format")?;
    transcript
        .entries
        .into_iter()
        .filter(|entry| !entry.text.trim().is_empty())
        .map(|entry| {
            let seconds = |offset: &str| {
                parse_timestamp(offset).ok_or_else(|| anyhow!("the transcript has a time in an unknown format"))
            };
            Ok(TranscriptCue {
                speaker: entry.speaker_display_name.map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()),
                start_s: seconds(&entry.start_offset)?,
                end_s: seconds(&entry.end_offset)?,
                text: entry.text.split_whitespace().collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    const JSON: &str = r#"{"$schema":"x","version":"1.0.0","type":"Transcript","entries":[
        {"id":"a/1-0","text":"Hola a todos,","speakerDisplayName":"Ana Ruiz","startOffset":"00:00:03.1200000","endOffset":"00:00:05.5000000"},
        {"id":"a/1-1","text":"empezamos.","speakerDisplayName":"Ana Ruiz","startOffset":"00:00:05.6000000","endOffset":"00:00:06.7400000"},
        {"id":"a/2-0","text":"  ","speakerDisplayName":"Bo","startOffset":"00:00:07.0000000","endOffset":"00:00:08.0000000"},
        {"id":"a/3-0","text":"Budget first.","startOffset":"01:00:09.0000000","endOffset":"01:00:10.0000000"}]}"#;

    fn cue(speaker: Option<&str>, start_s: f64, end_s: f64, text: &str) -> TranscriptCue {
        TranscriptCue { speaker: speaker.map(str::to_owned), start_s, end_s, text: text.into() }
    }

    fn link(extra: &str) -> Url {
        Url::parse(&format!(
            "https://teams.cloud.microsoft/l/meetingrecap?driveId=b!dr_1&driveItemId=01ITEM&fileUrl=https%3A%2F%2Fcontoso-my.sharepoint.com%2Fpersonal%2Fjdoe%2FDocuments%2FRecordings%2FSync-20261105_133311-Meeting%2520Recording.mp4%3Fweb%3D1{extra}"
        ))
        .unwrap()
    }

    #[test]
    fn a_recap_link_names_the_file_its_transcript_is_kept_with() {
        let file = MeetingFile::from_recap_link(&link("&threadId=19%3Aa")).unwrap();
        assert_eq!(
            file.url.as_str(),
            "https://contoso-my.sharepoint.com/personal/jdoe/Documents/Recordings/Sync-20261105_133311-Meeting%20Recording.mp4"
        );
        let urls: Vec<String> = file.api_urls().iter().map(Url::to_string).collect();
        assert_eq!(
            urls,
            [
                "https://contoso-my.sharepoint.com/personal/jdoe/_api/v2.1/drives/b!dr_1/items/01ITEM",
                "https://contoso-my.sharepoint.com/_api/v2.1/drives/b!dr_1/items/01ITEM",
            ]
        );
        for incomplete in [
            "https://teams.cloud.microsoft/l/meetingrecap?threadId=19%3Aa",
            "https://teams.cloud.microsoft/l/meetingrecap?fileUrl=https%3A%2F%2Fc.sharepoint.com%2Fa.mp4&driveId=d",
            "https://teams.cloud.microsoft/l/meetingrecap?fileUrl=http%3A%2F%2Fc.sharepoint.com%2Fa.mp4&driveId=d&driveItemId=i",
        ] {
            assert_eq!(MeetingFile::from_recap_link(&Url::parse(incomplete).unwrap()), None, "{incomplete}");
        }
    }

    #[test]
    fn both_formats_read_with_their_speakers_and_times() {
        let json = parse_transcript(JSON.into()).unwrap();
        assert_eq!(json.file_name, "teams-transcript.json");
        assert_eq!(
            json.cues,
            [
                cue(Some("Ana Ruiz"), 3.12, 6.74, "Hola a todos, empezamos."),
                cue(None, 3609.0, 3610.0, "Budget first."),
            ]
        );
        let vtt = parse_transcript("\u{feff}WEBVTT\n\n00:00:03.120 --> 00:00:06.740\n<v Ana Ruiz>Hola a todos.</v>".into()).unwrap();
        assert_eq!(vtt.file_name, "transcript.vtt");
        assert_eq!(vtt.cues, [cue(Some("Ana Ruiz"), 3.12, 6.74, "Hola a todos.")]);
    }

    #[test]
    fn anything_else_is_an_error_and_never_a_partial_transcript() {
        for raw in [
            "",
            "WEBVTT",
            r#"{"error":{"code":"itemNotFound"}}"#,
            r#"{"entries":[]}"#,
            r#"{"entries":[{"text":"a","startOffset":"00:00:01","endOffset":"00:00:02"},{"words":"b","startOffset":"00:00:02","endOffset":"00:00:03"}]}"#,
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\na\n\nsoon --> later\nb",
            r#"{"entries":[{"text":"a","startOffset":"00:00:01","endOffset":"00:00:02"},{"text":"b","startOffset":"soon","endOffset":"later"}]}"#,
        ] {
            assert!(parse_transcript(raw.into()).is_err(), "{raw}");
        }
    }

    /// Answers each request by the first route its path and query start with,
    /// and notes the request and whether it carried the session.
    fn serve(routes: Vec<(&'static str, u16, String)>) -> (String, Arc<Mutex<Vec<(String, bool)>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, own) = (seen.clone(), base.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(n) if n > 0 => request.extend_from_slice(&buffer[..n]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
                log.lock().unwrap().push((path.clone(), request.to_lowercase().contains("cookie: fedauth=secret")));
                let (status, body) = routes
                    .iter()
                    .find(|(route, ..)| path.starts_with(route))
                    .map(|(_, status, body)| (*status, body.replace("{base}", &own)))
                    .unwrap_or((404, "{}".into()));
                // A redirect's body is where it leads.
                let location = if status == 302 { format!("Location: {body}\r\n") } else { String::new() };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, seen)
    }

    fn file_on(base: &str) -> MeetingFile {
        MeetingFile {
            url: Url::parse(&format!("{base}/personal/jdoe/Documents/Recordings/a.mp4")).unwrap(),
            drive_id: "b!d".into(),
            item_id: "I".into(),
        }
    }

    const ITEM: &str = "/personal/jdoe/_api/v2.1/drives/b!d/items/I";

    #[tokio::test]
    async fn the_default_transcript_is_downloaded_with_the_session() {
        let listed = r#"{"media":{"transcripts":[
            {"id":"t1","temporaryDownloadUrl":"{base}/other"},
            {"id":"t2","isDefault":true,"temporaryDownloadUrl":"{base}/content?tempauth=x"}]}}"#;
        let (base, seen) = serve(vec![(ITEM, 200, listed.into()), ("/content?tempauth=x&format=json", 200, JSON.into())]);
        let transcript = fetch_with(&file_on(&base), "FedAuth=secret").await.unwrap().unwrap();
        assert_eq!(transcript.cues.len(), 2);
        assert_eq!(
            *seen.lock().unwrap(),
            [
                (format!("{ITEM}?$expand=media/transcripts"), true),
                ("/content?tempauth=x&format=json".to_owned(), true),
            ]
        );
    }

    #[tokio::test]
    async fn a_transcript_that_may_not_be_downloaded_is_read_as_the_player_does() {
        let (base, _) = serve(vec![
            ("/personal/jdoe/_api/v2.1/drives/b!d/items/I/media/transcripts/t1/streamContent", 200, JSON.into()),
            ("/personal/jdoe/_api/v2.1/drives/b!d/items/I/media/transcripts", 200, r#"{"value":[{"id":"t1","temporaryDownloadUrl":"{base}/content"}]}"#.into()),
            ("/content", 403, "{}".into()),
        ]);
        let transcript = fetch_with(&file_on(&base), "FedAuth=secret").await.unwrap().unwrap();
        assert_eq!(transcript.cues.len(), 2);
    }

    #[tokio::test]
    async fn the_session_is_not_sent_to_another_host() {
        let (elsewhere, seen) = serve(vec![("/content", 200, JSON.into())]);
        let listed = format!(r#"{{"media":{{"transcripts":[{{"id":"t1","temporaryDownloadUrl":"{elsewhere}/content"}}]}}}}"#);
        let (base, _) = serve(vec![(ITEM, 200, listed)]);
        assert!(fetch_with(&file_on(&base), "FedAuth=secret").await.unwrap().is_some());
        assert_eq!(*seen.lock().unwrap(), [("/content?format=json".to_owned(), false)]);
    }

    #[tokio::test]
    async fn no_transcript_and_no_answer_are_told_apart() {
        let (base, _) = serve(vec![(ITEM, 200, r#"{"media":{"transcripts":[]}}"#.into())]);
        assert!(fetch_with(&file_on(&base), "").await.unwrap().is_none());

        for unknown in [r#"{"id":"I"}"#, r#"{"value":[{"id":7}]}"#] {
            let (base, _) = serve(vec![("/", 200, unknown.into())]);
            let error = fetch_with(&file_on(&base), "").await.unwrap_err();
            assert!(format!("{error:#}").contains("unknown format"), "{error:#}");
        }

        let (base, _) = serve(vec![("/", 403, "denied".into())]);
        let error = fetch_with(&file_on(&base), "").await.unwrap_err();
        assert!(format!("{error:#}").contains("403"), "{error:#}");

        let (base, _) = serve(vec![
            ("/personal/jdoe/_api/v2.1/drives/b!d/items/I/media", 404, "{}".into()),
            (ITEM, 200, r#"{"media":{"transcripts":[{"id":"t1"}]}}"#.into()),
        ]);
        let error = fetch_with(&file_on(&base), "").await.unwrap_err();
        assert!(error.to_string().starts_with("SharePoint lists a transcript"), "{error}");
    }

    #[tokio::test]
    async fn a_redirect_chain_that_left_the_host_never_gets_the_session_back() {
        let (elsewhere, seen) = serve(vec![("/first", 302, "/second".into()), ("/second", 200, JSON.into())]);
        let (base, _) = serve(vec![
            (ITEM, 200, r#"{"media":{"transcripts":[{"id":"t1","temporaryDownloadUrl":"{base}/content"}]}}"#.into()),
            // Another host name for the same machine.
            ("/content", 302, format!("{}/first", elsewhere.replace("127.0.0.1", "localhost"))),
        ]);
        assert!(fetch_with(&file_on(&base), "FedAuth=secret").await.unwrap().is_some());
        assert_eq!(*seen.lock().unwrap(), [("/first".to_owned(), false), ("/second".to_owned(), false)]);
    }
}

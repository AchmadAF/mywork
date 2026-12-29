//! Serves the app's requests.

use std::{
    env,
    io::BufReader,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use anyhow::Result;
use ruang_ipc::{ListenerExt, Stream};
use ruang_proto::{
    ClientMessage, Event, HostInfo, PROTOCOL_VERSION, Request, Response, ServerMessage,
    read_message, write_message,
};

use crate::{
    VERSION, agents, files, git,
    session::{Client, Sessions},
    watch::Watch,
};

pub fn serve() -> Result<()> {
    let listener = ruang_ipc::listen()?;
    let sessions = Sessions::load(ruang_ipc::state_dir()?);
    let next = AtomicU64::new(1);
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let id = next.fetch_add(1, Ordering::Relaxed);
                let sessions = sessions.clone();
                thread::spawn(move || {
                    // Fails when the app goes away in the middle of something.
                    let _ = client(id, stream, &sessions);
                    sessions.remove_client(id);
                });
            }
            Err(error) => {
                eprintln!("ruangd: could not accept a connection: {error}");
                thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

fn host_info() -> HostInfo {
    let hostname = if cfg!(windows) {
        env::var("COMPUTERNAME").ok()
    } else {
        std::fs::read_to_string("/etc/hostname").ok()
    };
    HostInfo {
        daemon: VERSION.to_owned(),
        os: env::consts::OS.to_owned(),
        hostname: hostname.unwrap_or_default().trim().to_owned(),
        home: ruang_ipc::home_dir().unwrap_or_default().to_string_lossy().into_owned(),
    }
}

fn client(id: u64, stream: Stream, sessions: &Arc<Sessions>) -> Result<()> {
    let stream = Arc::new(stream);
    let mut reader = BufReader::new(&*stream);
    let Some(ClientMessage::Hello { version }) = read_message(&mut reader)? else {
        return Ok(());
    };
    let hello = ServerMessage::Hello { version: PROTOCOL_VERSION, host: host_info() };
    write_message(&mut &*stream, &hello)?;
    if version != PROTOCOL_VERSION {
        return Ok(());
    }

    let (client, queue) = Client::new(id);
    let output = stream.clone();
    thread::spawn(move || {
        while let Some(message) = queue.next() {
            if write_message(&mut &*output, &message).is_err() {
                return;
            }
        }
    });
    sessions.add_client(client.clone());
    let report = client.clone();
    let mut watch =
        Watch::new(move |paths| report.send(ServerMessage::Event(Event::FilesChanged { paths })));

    while let Some(message) = read_message(&mut reader)? {
        let ClientMessage::Request { id, request } = message else { continue };
        let respond = |client: &Client, result: Result<Response>| {
            let result = result.map_err(|error| format!("{error:#}"));
            client.send(ServerMessage::Response { id, result });
        };
        match request {
            Request::Watch { paths } => {
                watch.set(paths);
                respond(&client, Ok(Response::Done));
            }
            Request::Shutdown => {
                sessions.stop_all();
                // Written here, as the process ends before the queue would be.
                let done = ServerMessage::Response { id, result: Ok(Response::Done) };
                let _ = write_message(&mut &*stream, &done);
                std::process::exit(0);
            }
            // In order and at once, as typing is.
            request if is_quick(&request) => {
                respond(&client, handle(request, &client, sessions));
            }
            request => {
                let (client, sessions) = (client.clone(), sessions.clone());
                thread::spawn(move || {
                    respond(&client, handle(request, &client, &sessions));
                });
            }
        }
    }
    Ok(())
}

fn is_quick(request: &Request) -> bool {
    matches!(
        request,
        Request::ListSessions
            | Request::CreateSession(_)
            | Request::Attach { .. }
            | Request::Detach { .. }
            | Request::Input { .. }
            | Request::Resize { .. }
            | Request::Rename { .. }
            | Request::Restart { .. }
            | Request::MarkSeen { .. }
            | Request::AgentHook { .. }
    )
}

fn handle(request: Request, client: &Client, sessions: &Arc<Sessions>) -> Result<Response> {
    let done = |result: Result<()>| result.map(|()| Response::Done);
    match request {
        Request::ListSessions => Ok(Response::Sessions(sessions.list())),
        Request::CreateSession(new) => Ok(Response::Sessions(vec![sessions.create(new)?])),
        Request::Attach { session, cols, rows } => {
            done(sessions.attach(session, client, cols, rows))
        }
        Request::Detach { session } => done(sessions.detach(session, client)),
        Request::Input { session, data } => done(sessions.input(session, data)),
        Request::Resize { session, cols, rows } => done(sessions.resize(session, cols, rows)),
        Request::Rename { session, title } => done(sessions.rename(session, title)),
        Request::Restart { session } => done(sessions.restart(session)),
        Request::MarkSeen { session } => done(sessions.mark_seen(session)),
        Request::Close { session } => done(sessions.close(session)),

        Request::ListDir { path } => files::list(&path).map(Response::Dir),
        Request::ReadFile { path } => {
            files::read(&path).map(|(data, stamp)| Response::File { data, stamp })
        }
        Request::WriteFile { path, data, expected } => {
            files::write(&path, &data, expected).map(Response::Written)
        }
        Request::CreateFile { path } => done(files::create_file(&path)),
        Request::CreateDir { path } => done(files::create_dir(&path)),
        Request::RenamePath { from, to } => done(files::rename(&from, &to)),
        Request::TrashPath { path } => done(files::trash(&path)),

        Request::ListAgents => agents::list(&ruang_ipc::state_dir()?).map(Response::Agents),
        Request::StartAgents(start) => sessions.start_agents(start).map(Response::Sessions),
        Request::Transcript { session, after } => {
            sessions.transcript(session, after).map(Response::Transcript)
        }
        Request::SendPrompt { session, text } => done(sessions.send_prompt(session, &text)),
        Request::AgentHook { session, event } => done(sessions.agent_hook(session, event)),

        Request::GitStatus { path } => git::status(&path).map(Response::GitStatus),
        Request::GitDiff { path, base, file } => {
            git::diff(&path, base.as_deref(), file.as_deref()).map(Response::Diff)
        }
        Request::GitCommit { path, message } => git::commit(&path, &message).map(Response::Commit),
        Request::GitBranches { path } => git::branches(&path).map(Response::Branches),
        Request::GitInit { path } => done(git::init(&path)),
        Request::MergeSession { session } => sessions.merge(session).map(Response::Commit),
        Request::DiscardSession { session, force } => done(sessions.discard(session, force)),
        Request::KeepSession { session, force } => done(sessions.keep(session, force)),

        // Handled by the caller, which has what they need.
        Request::Watch { .. } | Request::Shutdown => Ok(Response::Done),
    }
}

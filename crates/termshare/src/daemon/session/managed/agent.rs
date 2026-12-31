//! One bounded ledger per session and hardware grant. Only the driver can
//! commit a queued agent transition. Completion outlives the IPC caller.
use super::*;
use crate::mcp::types::{Closed, HardwareControl, Opened, PortStatus, SerialChangeArgs};
use std::{collections::HashMap, sync::Weak};
use termshare_core::policy::Grant;

const LIMIT: usize = 64;

#[derive(Clone, serde::Serialize)]
#[serde(untagged)]
pub(in crate::daemon) enum SerialReceipt {
    Open(Opened),
    Close(Closed),
}

type Result<T> = std::result::Result<T, Rejected>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Intent {
    open: bool,
    revision: u64,
}

struct Entry {
    intent: Intent,
    result: Option<Result<SerialReceipt>>,
}

#[derive(Default)]
pub(super) struct Ledger {
    control: Uuid,
    entries: HashMap<Uuid, Entry>,
}

impl Ledger {
    pub(super) fn new(control: Uuid) -> Self {
        Self {
            control,
            entries: HashMap::new(),
        }
    }

    fn lookup(&self, request: Uuid, intent: Intent) -> Result<Option<SerialReceipt>> {
        if let Some(entry) = self.entries.get(&request) {
            if entry.intent != intent {
                return Err(Rejected::new(
                    "request_conflict",
                    "request ID already bound to another intent",
                ));
            }
            return entry
                .result
                .clone()
                .unwrap_or_else(|| {
                    Err(Rejected::new(
                        "in_progress",
                        "port request is still pending",
                    ))
                })
                .map(Some);
        }
        if self.entries.len() >= LIMIT {
            return Err(Rejected::new(
                "rate_limited",
                "hardware grant request limit reached",
            ));
        }
        Ok(None)
    }
}

fn unknown() -> Rejected {
    Rejected::new(
        "outcome_unknown",
        "inspect serial_status before taking further action",
    )
}

impl Handle {
    pub(in crate::daemon) fn agent_status(&self, grant: Grant) -> Result<PortStatus> {
        let data = self.current();
        let floor = data.core.visible_range(grant)?.start;
        let port = data.port.as_ref().ok_or_else(unmanaged)?;
        let control = data
            .core
            .serial_control()
            .filter(|(turn, _)| turn.grant == grant)
            .map(|(turn, left)| HardwareControl {
                control_id: turn.id.to_string(),
                remaining_ms: left.as_millis() as u64,
            });
        Ok(PortStatus {
            state: port.state,
            revision: port.revision.to_string(),
            stream_start: data.core.stream_start().max(floor).to_string(),
            input_available: data.accepts_input()
                && !data.status().in_flight
                && data.core.lease_for(grant)?.is_some(),
            uncertain_write: data.input.uncertain,
            control,
        })
    }

    pub(in crate::daemon) fn checked_receipt(
        &self,
        grant: Grant,
        control: Uuid,
        mut receipt: SerialReceipt,
    ) -> Result<SerialReceipt> {
        let data = self.current();
        data.core.authorize_serial(grant, control)?;
        // Retention can advance while this reply is queued or cached.
        if let SerialReceipt::Open(open) = &mut receipt {
            let floor = data.core.visible_range(grant)?.start;
            open.stream_start = floor.max(open.stream_start.parse()?).to_string();
        }
        Ok(receipt)
    }

    pub(in crate::daemon) async fn agent_change(
        self: &Arc<Self>,
        grant: Grant,
        args: SerialChangeArgs,
        open: bool,
    ) -> Result<SerialReceipt> {
        let control = Uuid::parse_str(&args.control_id)
            .map_err(|_| Rejected::from(Error::InvalidSerialRequest))?;
        let request = Uuid::parse_str(&args.request_id)
            .map_err(|_| Rejected::from(Error::InvalidSerialRequest))?;
        let revision = args
            .expected_revision
            .parse()
            .map_err(|_| Rejected::from(Error::InvalidSerialRequest))?;
        let intent = Intent { open, revision };
        let (done, result) = oneshot::channel();
        {
            let mut data = self.current();
            data.core.authorize(grant)?;
            let Backend::Managed(link) = &self.control else {
                return Err(unmanaged());
            };
            data.core.authorize_serial(grant, control)?;
            let ledger = &data.port.as_ref().unwrap().ledger;
            if let Some(receipt) = ledger.lookup(request, intent)? {
                return Ok(receipt);
            }
            let next = data.plan_change(open, revision)?;
            if next.is_none() {
                let receipt =
                    SerialReceipt::new(&self.port_snapshot(&data, false).expect("managed session"));
                data.port.as_mut().unwrap().ledger.entries.insert(
                    request,
                    Entry {
                        intent,
                        result: Some(Ok(receipt.clone())),
                    },
                );
                return Ok(receipt);
            }
            let permit = link.changes.try_reserve().map_err(|_| busy())?;
            data.port.as_mut().unwrap().ledger.entries.insert(
                request,
                Entry {
                    intent,
                    result: None,
                },
            );
            permit.send(Change::Agent(Box::new(Queued {
                session: Arc::downgrade(self),
                grant,
                control,
                request,
                intent,
                done,
            })));
        }
        result.await.unwrap_or_else(|_| Err(unknown()))
    }
}

impl SerialReceipt {
    fn new(status: &SerialStatus) -> Self {
        let revision = status.revision.to_string();
        let changed = status.changed;
        let uncertain_write = status.uncertain_write;
        match status.state {
            PortState::Open => Self::Open(Opened {
                state: "open",
                revision,
                changed,
                uncertain_write,
                stream_start: status.stream_start.clone(),
            }),
            PortState::Closed => Self::Close(Closed {
                state: "closed",
                revision,
                changed,
                uncertain_write,
            }),
            _ => unreachable!("only confirmed transitions have receipts"),
        }
    }
}

pub(in crate::daemon) struct Queued {
    session: Weak<Handle>,
    grant: Grant,
    control: Uuid,
    request: Uuid,
    intent: Intent,
    done: oneshot::Sender<Result<SerialReceipt>>,
}

impl Queued {
    fn finish(self, session: &Handle, result: Result<SerialReceipt>) {
        {
            let mut data = session.current();
            let ledger = &mut data.port.as_mut().unwrap().ledger;
            // A revoked grant's late acknowledgement cannot replace a new entry.
            if ledger.control == self.control
                && let Some(entry) = ledger.entries.get_mut(&self.request)
            {
                entry.result = Some(result.clone());
            }
        }
        let _ = self.done.send(result);
    }

    fn commit(&self, session: &Handle) -> Result<()> {
        let mut data = session.current();
        data.core.authorize_serial(self.grant, self.control)?;
        let next = data
            .plan_change(self.intent.open, self.intent.revision)?
            .ok_or_else(|| Rejected::from(Error::PortChanged))?;
        if self.done.is_closed() {
            return Err(unknown());
        }
        data.begin_change(next);
        session.publish();
        Ok(())
    }

    pub(in crate::daemon) fn dispatch(self) -> Option<(bool, supervisor::managed::Reply)> {
        let session = self.session.upgrade()?;
        if let Err(e) = self.commit(&session) {
            self.finish(&session, Err(e));
            return None;
        }
        let (tx, rx) = oneshot::channel();
        let Intent { open, revision } = self.intent;
        tokio::spawn(async move {
            let result = rx.await.unwrap_or(Err(Code::OutcomeUnknown));
            session.audit_change(
                &self.grant.bridge().0.to_string(),
                Uuid::new_v4(),
                open,
                revision,
                &result,
            );
            let receipt = result
                .map(|s| SerialReceipt::new(&s))
                .map_err(Rejected::device);
            self.finish(&session, receipt);
        });
        Some((open, tx))
    }
}

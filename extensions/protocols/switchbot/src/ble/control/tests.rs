//! The frames and the encryption against values made with Python's `cryptography` library, the
//! one pySwitchbot uses, and the orders against a stand-in lock.

use std::sync::{Arc, Mutex};

use super::*;
use crate::ble::link::{Boxed, Place, Places};
use crate::model::Bolt;

const KEY: &str = "5a:000102030405060708090a0b0c0d0e0f";

fn key() -> LockKey {
    KEY.parse().expect("a key")
}

fn bytes(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

fn ctr_cipher() -> Cipher {
    let answer = bytes("01000000f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff");
    Cipher::from_answer(key(), &answer).expect("an IV")
}

fn gcm_cipher() -> Cipher {
    let answer = bytes("01000100a0a1a2a3a4a5a6a7a8a9aaab00000000");
    Cipher::from_answer(key(), &answer).expect("an IV")
}

#[test]
fn frames_are_encrypted_as_the_reference_library_does() {
    let pro = LockModel::Pro;
    let frames = [
        (
            pro.listen(),
            "575af0f168a6c7f63452b04c",
            "575a9efaa48738a57e89b20e",
        ),
        (
            pro.command(LockAction::Lock),
            "575af0f169e9c6e9345231",
            "575ae511a5c839ba7e8933",
        ),
        (
            pro.command(LockAction::Unlock),
            "575af0f169e9c6e9345291",
            "575a31baa5c839ba7e8993",
        ),
        (pro.ask(), "575af0f169e846ec", "575acb4ca5c9b9bf"),
    ];
    for (frame, ctr, gcm) in frames {
        assert_eq!(ctr_cipher().seal(&frame).expect("sealed"), bytes(ctr));
        assert_eq!(gcm_cipher().seal(&frame).expect("sealed"), bytes(gcm));
    }
}

#[test]
fn answers_are_decrypted_and_a_gcm_iv_goes_up_by_one() {
    let info = bytes("01880000000000");
    assert_eq!(ctr_cipher().open(&bytes("01000000eea7c7e83452")), info);
    let mut gcm = gcm_cipher();
    assert_eq!(gcm.open(&bytes("01000000228638bb7e89")), info);
    assert_eq!(
        gcm.seal(&LockModel::Pro.ask()).expect("sealed"),
        bytes("575ac6bff3c6c041"),
        "the second command of the connection"
    );
}

#[test]
fn unlocking_never_pulls_the_latch() {
    assert_eq!(
        LockModel::Pro.command(LockAction::Lock),
        bytes("570f4e0101000000")
    );
    assert_eq!(
        LockModel::Pro.command(LockAction::Unlock),
        bytes("570f4e01010000a0")
    );
    assert_eq!(
        LockModel::Pro.command(LockAction::Open),
        bytes("570f4e0101000080")
    );
    assert_eq!(
        LockModel::Lock.command(LockAction::Lock),
        bytes("570f4e01011000")
    );
    assert_eq!(
        LockModel::Lock.command(LockAction::Unlock),
        bytes("570f4e010110a0")
    );
    assert_eq!(
        LockModel::Lite.command(LockAction::Open),
        bytes("570f4e01011080")
    );
}

/// The states pySwitchbot's own tests read.
#[test]
fn a_locks_state_is_read_by_its_model() {
    let read = |model: LockModel, info: &str| {
        let reading = model.read(&bytes(info)).expect("a state");
        (reading.bolt, reading.door_open)
    };
    assert_eq!(
        read(LockModel::Lock, "940000000000"),
        (Some(Bolt::Unlocked), Some(true))
    );
    assert_eq!(
        read(LockModel::Lite, "901000000000"),
        (Some(Bolt::Unlocked), None)
    );
    assert_eq!(
        read(LockModel::Pro, "9010000000c0"),
        (Some(Bolt::Locking), Some(true))
    );
    assert_eq!(
        read(LockModel::Ultra, "880000000040"),
        (Some(Bolt::Unlocked), Some(false))
    );
    assert_eq!(
        read(LockModel::VisionPro, "800000000000"),
        (Some(Bolt::Locked), Some(false))
    );
    assert_eq!(LockModel::Pro.read(&[0x80]), None, "too short");
}

#[test]
fn a_key_that_does_not_read_is_never_repeated() {
    assert!(!format!("{:?}", key()).contains("0102"));
    for bad in [
        "",
        "5a",
        "5a:0011",
        "zz:000102030405060708090a0b0c0d0e0f",
        "5a:é0102030405060708090a0b0c0d0e0",
    ] {
        let why = bad.parse::<LockKey>().expect_err(bad);
        assert!(bad.is_empty() || !why.contains(bad), "{why}");
    }
}

/// How the stand-in lock misbehaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Trouble {
    #[default]
    None,
    /// It can't be connected to.
    Unreachable,
    /// It is connected to, but never answers.
    Silent,
    /// It takes the command and the connection ends before it answers.
    LostAfterCommand,
    /// It answers the command with this status.
    Refuses(u8),
}

/// A stand-in Lock Pro: it holds the key, decrypts what it is sent, and turns its bolt. What it
/// was told is kept decrypted, for a test to look at.
#[derive(Debug, Clone, Default)]
pub struct FakeLock(pub Arc<Mutex<FakeState>>, Places);

/// How long the stand-in takes to disconnect.
const CLOSING: Duration = Duration::from_millis(50);

#[derive(Debug, Default)]
pub struct FakeState {
    pub trouble: Trouble,
    /// 0 locked, 1 unlocked, 2 locking, 3 unlocking.
    pub bolt: u8,
    pub commands: Vec<Vec<u8>>,
    pub connects: usize,
    pub connected: bool,
}

struct FakeLink {
    lock: FakeLock,
    answers: std::collections::VecDeque<Vec<u8>>,
    ended: bool,
    _place: Place,
}

const IV: [u8; 16] = [7; 16];

fn crypt(data: &mut [u8]) {
    ctr::Ctr128BE::<Aes128>::new(&key().key.into(), &IV.into()).apply_keystream(data);
}

impl Connector for FakeLock {
    fn connect(&self, mac: &str) -> Boxed<'static, Result<Box<dyn Link>, String>> {
        let lock = self.clone();
        let place = self.1.take(mac);
        Box::pin(async move {
            let place = place.await;
            let mut state = lock.0.lock().expect("the lock");
            state.connects += 1;
            if state.trouble == Trouble::Unreachable {
                return Err("it could not be connected to".into());
            }
            state.connected = true;
            drop(state);
            let closing = lock.clone();
            Ok(Box::new(FakeLink {
                lock,
                _place: Place::new(place, async move {
                    tokio::time::sleep(CLOSING).await;
                    closing.0.lock().expect("the lock").connected = false;
                }),
                answers: Default::default(),
                ended: false,
            }) as Box<dyn Link>)
        })
    }

    fn closed(&self) -> Boxed<'static, ()> {
        Box::pin(self.1.empty())
    }
}

impl Link for FakeLink {
    fn write(&mut self, frame: Vec<u8>) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move {
            let mut state = self.lock.0.lock().expect("the lock");
            if state.trouble == Trouble::Silent {
                return Ok(());
            }
            // A Bot or a curtain: nothing encrypted.
            if frame[1] == 0x01 || frame[1..3] == [0x0f, 0x45] {
                state.commands.push(frame);
                self.answers.push_back(vec![match state.trouble {
                    Trouble::Refuses(with) => with,
                    _ => 1,
                }]);
                return Ok(());
            }
            if frame == [0x57, 0, 0, 0, 0x0f, 0x21, 0x03, 0x5a] {
                let mut answer = vec![1, 0, 0, 0];
                answer.extend(IV);
                self.answers.push_back(answer);
                return Ok(());
            }
            assert_eq!(frame[..4], [0x57, 0x5a, IV[0], IV[1]], "an encrypted frame");
            let mut plain = frame[4..].to_vec();
            crypt(&mut plain);
            let mut status = 1;
            let mut body = vec![];
            match plain.as_slice() {
                [0x0e, ..] => {
                    // It says something of its own first, which is not the answer.
                    self.answers.push_back(vec![0x0f, 0, 0, 0, 1, 2, 3]);
                }
                [0x0f, 0x4e, .., action] => {
                    let action = *action;
                    state.commands.push(plain.clone());
                    match state.trouble {
                        Trouble::LostAfterCommand => {
                            self.ended = true;
                            return Ok(());
                        }
                        Trouble::Refuses(with) => status = with,
                        _ => state.bolt = if action == 0 { 2 } else { 3 },
                    }
                }
                [0x0f, 0x4f, 0x81, 0x04] => {
                    body = vec![0x80 | (state.bolt << 3), 0, 0, 0, 0, 0];
                    // The motor is there by the next question.
                    state.bolt = match state.bolt {
                        2 => 0,
                        3 => 1,
                        rest => rest,
                    };
                    crypt(&mut body);
                }
                other => panic!("a frame no lock takes: {other:02x?}"),
            }
            let mut answer = vec![status, 0, 0, 0];
            answer.extend(body);
            self.answers.push_back(answer);
            Ok(())
        })
    }

    fn answer(&mut self) -> Boxed<'_, Option<Vec<u8>>> {
        Box::pin(async move {
            match self.answers.pop_front() {
                Some(answer) => Some(answer),
                None if self.ended => None,
                None => std::future::pending().await,
            }
        })
    }
}

fn limits() -> Limits {
    Limits {
        send_by: Instant::now() + Duration::from_millis(200),
        answer: Duration::from_millis(200),
    }
}

fn order(action: LockAction) -> Order {
    Order::Lock {
        model: LockModel::Pro,
        key: key(),
        action,
    }
}

async fn with(trouble: Trouble) -> (FakeLock, Result<Option<Session>, Fault>) {
    let lock = FakeLock::default();
    lock.0.lock().expect("the lock").trouble = trouble;
    let result = carry_out(&lock, "AABBCCDDEE03", order(LockAction::Unlock), limits()).await;
    (lock, result)
}

#[tokio::test]
async fn an_unlocked_lock_says_where_its_bolt_is() {
    let (lock, session) = with(Trouble::None).await;
    let mut session = session.expect("accepted").expect("a lock's session");
    assert_eq!(
        session.read().await.expect("read").bolt,
        Some(Bolt::Unlocking)
    );
    assert_eq!(
        session.read().await.expect("read").bolt,
        Some(Bolt::Unlocked)
    );
    assert!(lock.0.lock().expect("the lock").connected);
    drop(session);
    lock.closed().await;
    assert!(!lock.0.lock().expect("the lock").connected, "let go of");
}

/// Only an order that surely did nothing may be tried another way.
#[tokio::test]
async fn a_fault_says_whether_the_command_may_have_been_carried_out() {
    for (trouble, sent) in [
        (Trouble::Unreachable, 0),
        (Trouble::Silent, 0),
        (Trouble::Refuses(3), 1),
        // "Not supported".
        (Trouble::Refuses(5), 1),
    ] {
        let (lock, result) = with(trouble).await;
        assert!(
            matches!(result, Err(Fault::NotDone(_))),
            "{trouble:?}: {result:?}"
        );
        assert_eq!(
            lock.0.lock().expect("the lock").commands.len(),
            sent,
            "{trouble:?}"
        );
    }
    let (lock, result) = with(Trouble::LostAfterCommand).await;
    assert!(matches!(result, Err(Fault::Unknown)), "{result:?}");
    assert_eq!(
        lock.0.lock().expect("the lock").commands.len(),
        1,
        "sent once"
    );
}

/// The same status means another thing to another device.
#[tokio::test]
async fn a_status_is_read_by_the_device_that_gave_it() {
    let say = async |order: Order, status| {
        let lock = FakeLock::default();
        lock.0.lock().expect("the lock").trouble = Trouble::Refuses(status);
        carry_out(&lock, "AABBCCDDEE03", order, limits())
            .await
            .map(drop)
    };
    for status in [1, 5] {
        assert_eq!(say(Order::bot(0), status).await, Ok(()), "{status}");
    }
    for order in [Order::curtain(100), Order::curtain_stop()] {
        assert_eq!(say(order.clone(), 1).await, Ok(()));
        let refused = say(order, 5).await;
        assert!(matches!(refused, Err(Fault::NotDone(_))), "{refused:?}");
    }
    // Pressed or not: it's not pressed again through the cloud.
    assert_eq!(say(Order::bot(0), 6).await, Err(Fault::Unknown));
}

#[tokio::test]
async fn a_low_battery_is_still_done() {
    assert!(with(Trouble::Refuses(6)).await.1.is_ok());
}

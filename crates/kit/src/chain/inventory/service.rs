//! One dedicated thread owns RPC reads. Subscribers receive coalesced changes.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

use super::{
    Snapshot,
    batch::{Reader, WALLETS_MAX, Wallet},
};

/// Bound commands and subscriptions to the runtime's strategy scope limit.
const SUBSCRIPTIONS_MAX: usize = 128;
/// A reader has a ten-second deadline. Registration can wait through one read.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
pub type Update = Result<Snapshot, String>;
pub type Observer = Arc<dyn Fn(solana_pubkey::Pubkey, Update) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub active_interval_ms: u64,
    pub idle_interval_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            active_interval_ms: 5_000,
            idle_interval_ms: 60_000,
        }
    }
}
impl Config {
    pub fn validate(&self) -> Result<(), String> {
        // Active data must refresh within the runtime's 15-second freshness gate.
        if !(250..=5_000).contains(&self.active_interval_ms)
            || !(self.active_interval_ms..=3_600_000).contains(&self.idle_interval_ms)
        {
            return Err("balance polling intervals outside bounds".into());
        }
        Ok(())
    }
}

struct Subscribe {
    wallet: Wallet,
    reply: oneshot::Sender<Result<watch::Receiver<Option<Update>>, String>>,
}
#[derive(Clone)]
pub struct Service {
    commands: mpsc::Sender<Subscribe>,
}
impl Service {
    pub fn start(
        url: String,
        wallets: Vec<Wallet>,
        config: Config,
        observer: Observer,
    ) -> Result<Self, String> {
        config.validate()?;
        if wallets.len() > WALLETS_MAX {
            return Err("wallet capacity exceeded".into());
        }
        let mut known = BTreeMap::new();
        for wallet in wallets {
            wallet.validate()?;
            if known.insert(wallet.owner, wallet).is_some() {
                return Err("duplicate wallet".into());
            }
        }
        let reader = Reader::new(url)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let (commands, receiver) = mpsc::channel(SUBSCRIPTIONS_MAX);
        std::thread::Builder::new()
            .name("mtx-balances".into())
            .spawn(move || {
                runtime.block_on(run(reader, known, config, observer, receiver));
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { commands })
    }
    /// Dropping the receiver unsubscribes. The worker retains declared accounts
    /// for idle portfolio reads, but stops fast polling without subscribers.
    pub async fn subscribe(
        &self,
        wallet: Wallet,
    ) -> Result<watch::Receiver<Option<Update>>, String> {
        wallet.validate()?;
        let (reply, receiver) = oneshot::channel();
        self.commands
            .try_send(Subscribe { wallet, reply })
            .map_err(|_| "balance worker unavailable or busy")?;
        tokio::time::timeout(REGISTER_TIMEOUT, receiver)
            .await
            .map_err(|_| "balance registration deadline")?
            .map_err(|_| "balance worker stopped")?
    }
}
struct Subscriber {
    owner: solana_pubkey::Pubkey,
    updates: watch::Sender<Option<Update>>,
}

fn register(
    known: &mut BTreeMap<solana_pubkey::Pubkey, Wallet>,
    subscribers: &mut Vec<Subscriber>,
    request: Subscribe,
) {
    subscribers.retain(|subscriber| !subscriber.updates.is_closed());
    let result = merge(known, &request.wallet).and_then(|wallet| {
        if subscribers.len() >= SUBSCRIPTIONS_MAX {
            return Err("balance subscriber capacity exceeded".into());
        }
        let (updates, receiver) = watch::channel(None);
        known.insert(wallet.owner, wallet);
        subscribers.push(Subscriber {
            owner: request.wallet.owner,
            updates,
        });
        Ok(receiver)
    });
    // A caller may time out while a network read completes; its dropped receiver
    // is pruned on the next iteration and never creates an immortal subscription.
    drop(request.reply.send(result));
}
fn merge(
    known: &BTreeMap<solana_pubkey::Pubkey, Wallet>,
    requested: &Wallet,
) -> Result<Wallet, String> {
    let mut wallet = known
        .get(&requested.owner)
        .cloned()
        .ok_or("wallet is outside configured scope")?;
    for token in &requested.tokens {
        if let Some(previous) = wallet
            .tokens
            .iter()
            .find(|entry| entry.address == token.address)
        {
            if previous != token {
                return Err("conflicting token account declaration".into());
            }
        } else {
            wallet.tokens.push(token.clone());
        }
    }
    wallet.validate()?;
    Ok(wallet)
}
async fn run(
    reader: Reader,
    mut known: BTreeMap<solana_pubkey::Pubkey, Wallet>,
    config: Config,
    observer: Observer,
    mut commands: mpsc::Receiver<Subscribe>,
) {
    let mut subscribers: Vec<Subscriber> = Vec::new();
    let mut next = tokio::time::Instant::now();
    loop {
        tokio::select! {
            request = commands.recv() => match request {
                Some(request) => { register(&mut known, &mut subscribers, request); next = tokio::time::Instant::now(); }
                None => return,
            },
            () = tokio::time::sleep_until(next) => {
                subscribers.retain(|subscriber| !subscriber.updates.is_closed());
                let wallets: Vec<_> = known.values().cloned().collect();
                let result = tokio::time::timeout(Duration::from_secs(10), reader.read(&wallets)).await
                    .unwrap_or_else(|_| Err("balance polling pass deadline".into()));
                for (index, wallet) in wallets.iter().enumerate() {
                    let update = result.as_ref().map(|values| values[index].clone()).map_err(Clone::clone);
                    observer(wallet.owner, update.clone());
                    for subscriber in subscribers.iter().filter(|subscriber| subscriber.owner == wallet.owner) {
                        subscriber.updates.send_if_modified(|previous| {
                            let changed = balances_changed(previous.as_ref(), &update);
                            *previous = Some(update.clone());
                            changed
                        });
                    }
                }
                let interval = polling_interval(&config, subscribers.len());
                next = tokio::time::Instant::now() + Duration::from_millis(interval);
            }
        }
    }
}
fn polling_interval(config: &Config, subscribers: usize) -> u64 {
    assert!(subscribers <= SUBSCRIPTIONS_MAX);
    if subscribers == 0 {
        config.idle_interval_ms
    } else {
        config.active_interval_ms
    }
}

fn balances_changed(previous: Option<&Update>, next: &Update) -> bool {
    match (previous, next) {
        (Some(Ok(previous)), Ok(next)) => {
            previous.native_lamports != next.native_lamports || previous.tokens != next.tokens
        }
        (Some(Err(previous)), Err(next)) => previous != next,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intervals_and_change_notifications_are_bounded() {
        assert!(Config::default().validate().is_ok());
        assert!(
            Config {
                active_interval_ms: 0,
                ..Config::default()
            }
            .validate()
            .is_err()
        );
        let first = Ok(Snapshot {
            owner: "synthetic".into(),
            slot: 1,
            native_lamports: 3,
            tokens: vec![],
        });
        let mut next = first.clone();
        next.as_mut().unwrap().slot = 2;
        assert!(!balances_changed(Some(&first), &next));
        next.as_mut().unwrap().native_lamports = 4;
        assert!(balances_changed(Some(&first), &next));
        assert!(balances_changed(Some(&first), &Err("unavailable".into())));
    }
    #[tokio::test]
    async fn registration_deduplicates_accounts_and_drop_restores_idle_rate() {
        use super::super::batch::TokenAccount;
        let owner = solana_pubkey::Pubkey::new_unique();
        let token = TokenAccount {
            address: solana_pubkey::Pubkey::new_unique(),
            mint: solana_pubkey::Pubkey::new_unique(),
            program: crate::token::TOKEN_PROGRAM_ID,
        };
        let wallet = Wallet {
            owner,
            tokens: vec![token.clone()],
        };
        let mut known = BTreeMap::from([(
            owner,
            Wallet {
                owner,
                tokens: vec![],
            },
        )]);
        let mut subscribers = vec![];
        let (reply, result) = oneshot::channel();
        register(
            &mut known,
            &mut subscribers,
            Subscribe {
                wallet: wallet.clone(),
                reply,
            },
        );
        let first = result.await.unwrap().unwrap();
        let (reply, result) = oneshot::channel();
        register(
            &mut known,
            &mut subscribers,
            Subscribe {
                wallet: wallet.clone(),
                reply,
            },
        );
        let second = result.await.unwrap().unwrap();
        assert_eq!(known[&owner].tokens.len(), 1);
        assert_eq!(
            polling_interval(&Config::default(), subscribers.len()),
            5_000
        );
        let mut conflict = wallet.clone();
        conflict.tokens[0].mint = solana_pubkey::Pubkey::new_unique();
        assert!(merge(&known, &conflict).is_err());
        assert!(
            merge(
                &known,
                &Wallet {
                    owner: solana_pubkey::Pubkey::new_unique(),
                    tokens: vec![]
                }
            )
            .is_err()
        );
        drop((first, second));
        subscribers.retain(|subscriber| !subscriber.updates.is_closed());
        assert_eq!(
            polling_interval(&Config::default(), subscribers.len()),
            60_000
        );
        assert_eq!(
            known[&owner].tokens, wallet.tokens,
            "idle portfolio retains declared accounts"
        );
    }
}

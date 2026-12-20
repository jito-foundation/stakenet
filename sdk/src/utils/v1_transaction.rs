//! Transaction V1 (SIMD-0385) support. All transactions built by the SDK, keeper and CLI
//! use this format.
//!
//! V1 transactions differ from legacy transactions in three ways that matter here:
//! - Compute budget settings live in the message header (`TransactionConfig`) instead of
//!   `ComputeBudget` program instructions. Callers describe them with [`ComputeBudget`].
//!   The priority fee is a total in lamports, not a per-CU price in micro-lamports.
//! - The maximum serialized size is 4096 bytes instead of 1232 bytes.
//! - There are no address lookup tables and at most 64 account addresses and 64 instructions.
//!
//! The pinned `solana-client` (2.3.x) cannot serialize V1 transactions, so they are encoded
//! here with `solana-message` and submitted to the RPC as raw base64.

use std::str::FromStr;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::json;
use solana_client::client_error::{ClientError, ClientErrorKind};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_client::rpc_config::{RpcSendTransactionConfig, RpcSimulateTransactionConfig};
use solana_client::rpc_request::RpcRequest;
use solana_client::rpc_response::RpcSimulateTransactionResult;
use solana_message::{
    v1::{self, TransactionConfig},
    Address, Hash as V1Hash, Instruction as V1Instruction,
};
use solana_program::hash::Hash;
use solana_sdk::{
    commitment_config::CommitmentConfig, instruction::AccountMeta, instruction::Instruction,
    pubkey::Pubkey, signature::Signature, signer::signers::Signers,
};
use solana_transaction_status::UiTransactionEncoding;

pub use solana_message::v1::{MAX_ADDRESSES, MAX_INSTRUCTIONS, MAX_TRANSACTION_SIZE};

/// Default compute unit limit per instruction when no limit is set (matches the runtime).
const DEFAULT_INSTRUCTION_COMPUTE_UNIT_LIMIT: u32 = 200_000;
/// Maximum compute units per transaction.
pub const MAX_COMPUTE_UNIT_LIMIT: u32 = 1_400_000;
/// Maximum loaded accounts data size (64 MiB), the implicit default for legacy transactions.
const MAX_LOADED_ACCOUNTS_DATA_SIZE_BYTES: u32 = 64 * 1024 * 1024;
const MICRO_LAMPORTS_PER_LAMPORT: u128 = 1_000_000;

const COMPUTE_BUDGET_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("ComputeBudget111111111111111111111111111111");

/// Compute budget settings for a V1 transaction. These are written into the message
/// header (`TransactionConfig`); there are no `ComputeBudget` program instructions.
///
/// Unset values fall back to what the runtime applies to legacy transactions, because
/// V1 itself treats a missing compute unit limit or loaded accounts limit as `0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ComputeBudget {
    /// Compute unit limit. Defaults to 200k per instruction, capped at 1.4M.
    pub compute_unit_limit: Option<u32>,

    /// Priority fee as a price in micro-lamports per compute unit.
    pub compute_unit_price: Option<u64>,

    /// Heap frame size in bytes (multiple of 1024, 32KB..=256KB). Defaults to 32KB.
    pub heap_size: Option<u32>,

    /// Maximum loaded account data in bytes. Defaults to 64MiB.
    pub loaded_accounts_data_size_limit: Option<u32>,
}

impl ComputeBudget {
    /// Builds the V1 `TransactionConfig` for a transaction with `num_instructions`
    /// instructions.
    pub fn to_transaction_config(&self, num_instructions: usize) -> TransactionConfig {
        let compute_unit_limit = self
            .compute_unit_limit
            .unwrap_or_else(|| {
                DEFAULT_INSTRUCTION_COMPUTE_UNIT_LIMIT.saturating_mul(num_instructions as u32)
            })
            .min(MAX_COMPUTE_UNIT_LIMIT);

        let mut config = TransactionConfig::empty()
            .with_compute_unit_limit(compute_unit_limit)
            .with_loaded_accounts_data_size_limit(
                self.loaded_accounts_data_size_limit
                    .unwrap_or(MAX_LOADED_ACCOUNTS_DATA_SIZE_BYTES),
            );

        if let Some(price) = self.compute_unit_price {
            config = config.with_priority_fee(priority_fee_lamports(price, compute_unit_limit));
        }
        if let Some(heap_size) = self.heap_size {
            config = config.with_heap_size(heap_size);
        }

        config
    }
}

/// The instructions of one transaction together with its compute budget.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackagedTransaction {
    pub instructions: Vec<Instruction>,
    pub compute_budget: ComputeBudget,
}

impl PackagedTransaction {
    pub fn new(instructions: Vec<Instruction>, compute_budget: ComputeBudget) -> Self {
        Self {
            instructions,
            compute_budget,
        }
    }
}

/// Converts a per-CU price in micro-lamports to the total priority fee in lamports,
/// rounding up the same way the runtime does for legacy transactions.
pub fn priority_fee_lamports(compute_unit_price: u64, compute_unit_limit: u32) -> u64 {
    let micro_lamports = (compute_unit_price as u128).saturating_mul(compute_unit_limit as u128);
    let lamports = micro_lamports.div_ceil(MICRO_LAMPORTS_PER_LAMPORT);
    u64::try_from(lamports).unwrap_or(u64::MAX)
}

fn to_address(pubkey: &Pubkey) -> Address {
    Address::new_from_array(pubkey.to_bytes())
}

fn to_v1_instruction(ix: &Instruction) -> V1Instruction {
    V1Instruction {
        program_id: to_address(&ix.program_id),
        accounts: ix
            .accounts
            .iter()
            .map(|meta: &AccountMeta| solana_message::AccountMeta {
                pubkey: to_address(&meta.pubkey),
                is_signer: meta.is_signer,
                is_writable: meta.is_writable,
            })
            .collect(),
        data: ix.data.clone(),
    }
}

/// Compiles `instructions` into a V1 message with `compute_budget` in its header.
pub fn compile_v1_message(
    payer: &Pubkey,
    instructions: &[Instruction],
    compute_budget: &ComputeBudget,
    blockhash: Hash,
) -> Result<v1::Message, String> {
    // The runtime ignores these in V1, so they would silently do nothing.
    if instructions
        .iter()
        .any(|ix| ix.program_id == COMPUTE_BUDGET_PROGRAM_ID)
    {
        return Err(
            "ComputeBudget instructions have no effect in V1 transactions; use `ComputeBudget`"
                .to_string(),
        );
    }

    let config = compute_budget.to_transaction_config(instructions.len());
    let instructions: Vec<V1Instruction> = instructions.iter().map(to_v1_instruction).collect();

    let message = v1::Message::try_compile_with_config(
        &to_address(payer),
        &instructions,
        V1Hash::new_from_array(blockhash.to_bytes()),
        config,
    )
    .map_err(|e| format!("failed to compile v1 message: {e:?}"))?;

    message
        .validate()
        .map_err(|e| format!("invalid v1 message: {e:?}"))?;

    Ok(message)
}

/// A signed V1 transaction in wire format.
#[derive(Debug, Clone)]
pub struct V1Transaction {
    pub signatures: Vec<Signature>,
    pub blockhash: Hash,
    pub wire: Vec<u8>,
}

impl V1Transaction {
    /// Signs `message` with `signers`, which must cover every required signer.
    /// Pass `allow_missing_signers` to fill unmatched signers with default signatures
    /// (for simulation with `sig_verify: false`).
    pub fn try_new<T: Signers + ?Sized>(
        message: &v1::Message,
        signers: &T,
        allow_missing_signers: bool,
    ) -> Result<Self, String> {
        // `serialize` includes the version byte; signatures cover the full message bytes.
        let message_bytes = message.serialize();
        let num_signers = message.header.num_required_signatures as usize;

        let signer_pubkeys = signers
            .try_pubkeys()
            .map_err(|e| format!("failed to get signer pubkeys: {e}"))?;
        let signer_signatures = signers
            .try_sign_message(&message_bytes)
            .map_err(|e| format!("failed to sign v1 message: {e}"))?;

        let signatures = message.account_keys[..num_signers]
            .iter()
            .map(|key| {
                match signer_pubkeys
                    .iter()
                    .position(|pubkey| pubkey.to_bytes() == key.to_bytes())
                {
                    Some(index) => Ok(signer_signatures[index]),
                    None if allow_missing_signers => Ok(Signature::default()),
                    None => Err(format!("missing signer for {key}")),
                }
            })
            .collect::<Result<Vec<_>, String>>()?;

        let mut wire = message_bytes;
        for signature in &signatures {
            wire.extend_from_slice(signature.as_ref());
        }

        if wire.len() > MAX_TRANSACTION_SIZE {
            return Err(format!(
                "v1 transaction too large: {} > {MAX_TRANSACTION_SIZE} bytes",
                wire.len()
            ));
        }

        Ok(Self {
            signatures,
            blockhash: Hash::new_from_array(message.lifetime_specifier.to_bytes()),
            wire,
        })
    }

    /// Compiles `instructions` into a V1 message and signs it, like
    /// `Transaction::new_signed_with_payer`. Every required signer must be in `signers`.
    pub fn new_signed_with_payer<T: Signers + ?Sized>(
        instructions: &[Instruction],
        compute_budget: &ComputeBudget,
        payer: &Pubkey,
        signers: &T,
        blockhash: Hash,
    ) -> Result<Self, String> {
        let message = compile_v1_message(payer, instructions, compute_budget, blockhash)?;
        Self::try_new(&message, signers, false)
    }

    /// The transaction id (fee payer's signature).
    pub fn signature(&self) -> Signature {
        self.signatures[0]
    }

    /// Serialized size in bytes.
    pub fn size(&self) -> usize {
        self.wire.len()
    }
}

fn custom_error(message: String) -> ClientError {
    ClientError::from(ClientErrorKind::Custom(message))
}

/// Sends a V1 transaction as raw base64 through `sendTransaction`.
pub async fn send_v1_transaction(
    client: &RpcClient,
    transaction: &V1Transaction,
    config: RpcSendTransactionConfig,
) -> Result<Signature, ClientError> {
    // Same defaults as `RpcClient::send_transaction_with_config`.
    let config = RpcSendTransactionConfig {
        encoding: Some(UiTransactionEncoding::Base64),
        preflight_commitment: Some(config.preflight_commitment.unwrap_or_default()),
        ..config
    };

    let signature: String = client
        .send(
            RpcRequest::SendTransaction,
            json!([STANDARD.encode(&transaction.wire), config]),
        )
        .await?;

    let signature = Signature::from_str(&signature)
        .map_err(|e| custom_error(format!("failed to parse signature: {e}")))?;

    // Mirror `RpcClient::send_transaction`: a mismatched signature means the RPC
    // response cannot be trusted for confirmation.
    if signature != transaction.signatures[0] {
        return Err(custom_error(format!(
            "RPC node returned mismatched signature {signature:?}, expected {:?}",
            transaction.signatures[0]
        )));
    }

    Ok(signature)
}

/// Sends a V1 transaction with the client's commitment as preflight commitment.
/// Equivalent to `RpcClient::send_transaction`.
pub async fn send_v1_transaction_default(
    client: &RpcClient,
    transaction: &V1Transaction,
) -> Result<Signature, ClientError> {
    send_v1_transaction(
        client,
        transaction,
        RpcSendTransactionConfig {
            preflight_commitment: Some(client.commitment().commitment),
            ..RpcSendTransactionConfig::default()
        },
    )
    .await
}

/// Sends a V1 transaction and waits for `commitment` with a progress spinner.
/// Equivalent to `RpcClient::send_and_confirm_transaction_with_spinner_and_config`.
pub async fn send_and_confirm_v1_transaction_with_spinner(
    client: &RpcClient,
    transaction: &V1Transaction,
    commitment: CommitmentConfig,
    config: RpcSendTransactionConfig,
) -> Result<Signature, ClientError> {
    let signature = send_v1_transaction(client, transaction, config).await?;
    client
        .confirm_transaction_with_spinner(&signature, &transaction.blockhash, commitment)
        .await?;
    Ok(signature)
}

/// Simulates a V1 transaction as raw base64 through `simulateTransaction`.
pub async fn simulate_v1_transaction(
    client: &RpcClient,
    transaction: &V1Transaction,
    config: RpcSimulateTransactionConfig,
) -> solana_client::client_error::Result<
    solana_client::rpc_response::Response<RpcSimulateTransactionResult>,
> {
    let config = RpcSimulateTransactionConfig {
        encoding: Some(UiTransactionEncoding::Base64),
        commitment: Some(config.commitment.unwrap_or_else(|| client.commitment())),
        ..config
    };

    client
        .send(
            RpcRequest::SimulateTransaction,
            json!([STANDARD.encode(&transaction.wire), config]),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::compute_budget::ComputeBudgetInstruction;
    use solana_sdk::{signature::Keypair, signer::Signer};

    fn test_ix(program_id: Pubkey, accounts: usize) -> Instruction {
        Instruction {
            program_id,
            accounts: (0..accounts)
                .map(|_| AccountMeta::new(Pubkey::new_unique(), false))
                .collect(),
            data: vec![7; 16],
        }
    }

    #[test]
    fn test_priority_fee_lamports_rounds_up() {
        // 20_000 micro-lamports * 200_000 CU = 4_000 lamports
        assert_eq!(priority_fee_lamports(20_000, 200_000), 4_000);
        assert_eq!(priority_fee_lamports(1, 1), 1);
        assert_eq!(priority_fee_lamports(0, 1_400_000), 0);
    }

    #[test]
    fn test_compute_budget_to_transaction_config() {
        let budget = ComputeBudget {
            compute_unit_limit: Some(300_000),
            compute_unit_price: Some(20_000),
            heap_size: Some(256 * 1024),
            loaded_accounts_data_size_limit: None,
        };

        let config = budget.to_transaction_config(1);
        assert_eq!(config.compute_unit_limit, Some(300_000));
        assert_eq!(config.priority_fee, Some(6_000));
        assert_eq!(config.heap_size, Some(256 * 1024));
        assert_eq!(
            config.loaded_accounts_data_size_limit,
            Some(MAX_LOADED_ACCOUNTS_DATA_SIZE_BYTES)
        );
    }

    #[test]
    fn test_compute_budget_defaults() {
        let config = ComputeBudget::default().to_transaction_config(2);
        assert_eq!(config.compute_unit_limit, Some(400_000));
        assert_eq!(config.priority_fee, None);
        assert_eq!(config.heap_size, None);

        let config = ComputeBudget::default().to_transaction_config(10);
        assert_eq!(config.compute_unit_limit, Some(MAX_COMPUTE_UNIT_LIMIT));

        let config = ComputeBudget {
            compute_unit_limit: Some(u32::MAX),
            ..Default::default()
        }
        .to_transaction_config(1);
        assert_eq!(config.compute_unit_limit, Some(MAX_COMPUTE_UNIT_LIMIT));
    }

    #[test]
    fn test_rejects_compute_budget_instructions() {
        let payer = Keypair::new();
        let ixs = [
            ComputeBudgetInstruction::set_compute_unit_limit(1),
            test_ix(Pubkey::new_unique(), 1),
        ];
        let err = compile_v1_message(
            &payer.pubkey(),
            &ixs,
            &ComputeBudget::default(),
            Hash::default(),
        )
        .unwrap_err();
        assert!(err.contains("ComputeBudget instructions"));
    }

    #[test]
    fn test_v1_transaction_wire_format() {
        let payer = Keypair::new();
        let program = Pubkey::new_unique();
        let blockhash = Hash::new_unique();
        let ixs = vec![test_ix(program, 3)];
        let budget = ComputeBudget {
            compute_unit_price: Some(1_000),
            ..Default::default()
        };

        let tx = V1Transaction::new_signed_with_payer(
            &ixs,
            &budget,
            &payer.pubkey(),
            &[&payer],
            blockhash,
        )
        .unwrap();
        let v1_tx = &tx;

        assert_eq!(v1_tx.wire[0], v1::V1_PREFIX);
        assert_eq!(tx.size(), v1_tx.wire.len());
        assert!(tx.size() <= MAX_TRANSACTION_SIZE);

        // Wire = message bytes || signatures
        let message_len = v1_tx.wire.len() - 64;
        let message = v1::deserialize(&v1_tx.wire[1..message_len]).unwrap();
        assert_eq!(message.serialize(), v1_tx.wire[..message_len].to_vec());
        assert_eq!(
            message.account_keys[0].to_bytes(),
            payer.pubkey().to_bytes()
        );
        assert_eq!(message.lifetime_specifier.to_bytes(), blockhash.to_bytes());
        assert_eq!(message.instructions.len(), 1);
        assert_eq!(message.config.priority_fee, Some(200));

        assert_eq!(tx.signature(), v1_tx.signatures[0]);
        assert!(tx
            .signature()
            .verify(payer.pubkey().as_ref(), &v1_tx.wire[..message_len]));
        assert_eq!(&v1_tx.wire[message_len..], tx.signature().as_ref());
    }

    #[test]
    fn test_v1_transaction_matches_solana_transaction_crate() {
        use solana_transaction_v1::versioned::VersionedTransaction;

        let payer = Keypair::new();
        let program = Pubkey::new_unique();
        let ixs = vec![test_ix(program, 4), test_ix(program, 2)];
        let budget = ComputeBudget {
            compute_unit_limit: Some(250_000),
            compute_unit_price: Some(5_000),
            ..Default::default()
        };

        let tx = V1Transaction::new_signed_with_payer(
            &ixs,
            &budget,
            &payer.pubkey(),
            &[&payer],
            Hash::new_unique(),
        )
        .unwrap();

        let parsed: VersionedTransaction = wincode::deserialize(&tx.wire).unwrap();
        parsed.sanitize().unwrap();
        assert_eq!(
            parsed.version(),
            solana_transaction_v1::versioned::TransactionVersion::Number(1)
        );
        assert_eq!(parsed.signatures[0].as_ref(), tx.signatures[0].as_ref());
        parsed.verify_and_hash_message().unwrap();
        assert_eq!(wincode::serialize(&parsed).unwrap(), tx.wire);
    }

    #[test]
    fn test_v1_transaction_missing_signer() {
        let payer = Keypair::new();
        let other = Keypair::new();
        let message = compile_v1_message(
            &payer.pubkey(),
            &[test_ix(Pubkey::new_unique(), 1)],
            &ComputeBudget::default(),
            Hash::default(),
        )
        .unwrap();

        assert!(V1Transaction::try_new(&message, &[&other], false).is_err());
        let tx = V1Transaction::try_new(&message, &[&other], true).unwrap();
        assert_eq!(tx.signatures, vec![Signature::default()]);
    }

    #[test]
    fn test_v1_transaction_multiple_signers() {
        let payer = Keypair::new();
        let authority = Keypair::new();
        let mut ix = test_ix(Pubkey::new_unique(), 1);
        ix.accounts
            .push(AccountMeta::new_readonly(authority.pubkey(), true));
        let blockhash = Hash::new_unique();

        // Signer order differs from account order on purpose.
        let budget = ComputeBudget::default();
        let tx = V1Transaction::new_signed_with_payer(
            &[ix.clone()],
            &budget,
            &payer.pubkey(),
            &[&authority, &payer],
            blockhash,
        )
        .unwrap();

        let missing = V1Transaction::new_signed_with_payer(
            &[ix],
            &budget,
            &payer.pubkey(),
            &[&payer],
            blockhash,
        );
        assert!(missing.is_err(), "expected missing signer error");

        let message_len = tx.wire.len() - 2 * 64;
        let message = &tx.wire[..message_len];
        assert!(tx.signatures[0].verify(payer.pubkey().as_ref(), message));
        assert!(tx.signatures[1].verify(authority.pubkey().as_ref(), message));
        assert_eq!(tx.signature(), tx.signatures[0]);
        assert_eq!(tx.blockhash, blockhash);
    }

    #[test]
    fn test_v1_rejects_too_many_accounts() {
        let payer = Keypair::new();
        let ix = test_ix(Pubkey::new_unique(), MAX_ADDRESSES as usize);
        assert!(compile_v1_message(
            &payer.pubkey(),
            &[ix],
            &ComputeBudget::default(),
            Hash::default()
        )
        .is_err());
    }
}

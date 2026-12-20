//! V1 (SIMD-0385) transaction building and sending for the CLI.
//!
//! `CliTransaction::new_signed_with_payer` mirrors `Transaction::new_signed_with_payer`,
//! and `RpcClientExt` provides send methods with the same semantics as
//! `RpcClient::send_and_confirm_transaction_with_spinner*`.

use solana_client::{
    client_error::ClientError, nonblocking::rpc_client::RpcClient,
    rpc_config::RpcSendTransactionConfig,
};
use solana_program::{hash::Hash, instruction::Instruction};
use solana_sdk::{
    commitment_config::CommitmentConfig, pubkey::Pubkey, signature::Signature,
    signer::signers::Signers,
};
use stakenet_sdk::utils::v1_transaction::{
    send_and_confirm_v1_transaction_with_spinner, ComputeBudget, V1Transaction,
};

/// A signed V1 transaction.
pub struct CliTransaction(V1Transaction);

impl CliTransaction {
    /// Same shape as `Transaction::new_signed_with_payer`.
    ///
    /// # Panics
    ///
    /// Panics if signing fails or the V1 message cannot be built (e.g. too many accounts
    /// or over 4096 bytes), matching the panicking behavior of the legacy constructor.
    pub fn new_signed_with_payer<T: Signers + ?Sized>(
        instructions: &[Instruction],
        compute_budget: &ComputeBudget,
        payer: Option<&Pubkey>,
        signers: &T,
        blockhash: Hash,
    ) -> Self {
        let payer = payer.expect("payer is required");
        match V1Transaction::new_signed_with_payer(
            instructions,
            compute_budget,
            payer,
            signers,
            blockhash,
        ) {
            Ok(tx) => Self(tx),
            Err(e) => panic!("failed to build v1 transaction: {e}"),
        }
    }

    pub fn inner(&self) -> &V1Transaction {
        &self.0
    }
}

#[allow(async_fn_in_trait)]
pub trait RpcClientExt {
    async fn send_and_confirm_cli_transaction_with_spinner(
        &self,
        transaction: &CliTransaction,
    ) -> Result<Signature, ClientError>;

    async fn send_and_confirm_cli_transaction_with_spinner_and_config(
        &self,
        transaction: &CliTransaction,
        commitment: CommitmentConfig,
        config: RpcSendTransactionConfig,
    ) -> Result<Signature, ClientError>;
}

impl RpcClientExt for RpcClient {
    async fn send_and_confirm_cli_transaction_with_spinner(
        &self,
        transaction: &CliTransaction,
    ) -> Result<Signature, ClientError> {
        let commitment = self.commitment();
        self.send_and_confirm_cli_transaction_with_spinner_and_config(
            transaction,
            commitment,
            RpcSendTransactionConfig {
                preflight_commitment: Some(commitment.commitment),
                ..RpcSendTransactionConfig::default()
            },
        )
        .await
    }

    async fn send_and_confirm_cli_transaction_with_spinner_and_config(
        &self,
        transaction: &CliTransaction,
        commitment: CommitmentConfig,
        config: RpcSendTransactionConfig,
    ) -> Result<Signature, ClientError> {
        send_and_confirm_v1_transaction_with_spinner(self, &transaction.0, commitment, config).await
    }
}

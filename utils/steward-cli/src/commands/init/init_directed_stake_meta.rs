//! Directed Stake Meta Account Initialization
//!
//! This command provides functionality to initialize the [`DirectedStakeMeta`] account
//! in the `jito_steward` program. This account stores metadata for managing directed
//! stake operations within the steward system.

use crate::utils::cli_transaction::{CliTransaction, RpcClientExt};
use std::sync::Arc;

use anchor_lang::{InstructionData, ToAccountMetas};
use anyhow::Result;
use jito_steward::state::directed_stake::DirectedStakeMeta;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_program::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::read_keypair_file;
use solana_sdk::signer::Signer;
use stakenet_sdk::utils::transactions::print_base58_tx;

use crate::commands::command_args::InitDirectedStakeMeta;

/// Initializes the [`DirectedStakeMeta`] account for a given steward configuration.
pub async fn command_init_directed_stake_meta(
    args: InitDirectedStakeMeta,
    client: &Arc<RpcClient>,
    program_id: Pubkey,
) -> Result<()> {
    let authority_keypair = read_keypair_file(&args.authority_keypair_path)
        .map_err(|e| anyhow::anyhow!("Failed to read keypair: {e}"))?;
    let authority_pubkey = authority_keypair.pubkey();

    let (directed_stake_meta_pda, _bump) = Pubkey::find_program_address(
        &[DirectedStakeMeta::SEED, args.steward_config.as_ref()],
        &program_id,
    );

    println!("Initializing DirectedStakeMeta...");
    println!("  Authority: {authority_pubkey}");
    println!("  Steward Config: {}", args.steward_config);
    println!("  DirectedStakeMeta PDA: {directed_stake_meta_pda}");

    let instruction = Instruction {
        program_id,
        accounts: jito_steward::accounts::InitializeDirectedStakeMeta {
            config: args.steward_config,
            directed_stake_meta: directed_stake_meta_pda,
            clock: solana_program::sysvar::clock::ID,
            system_program: solana_sdk::system_program::ID,
            authority: authority_pubkey,
        }
        .to_account_metas(None),
        data: jito_steward::instruction::InitializeDirectedStakeMeta {}.data(),
    };

    let blockhash = client.get_latest_blockhash().await?;

    let compute_budget = args.transaction_parameters.compute_budget();
    let ixs = vec![instruction];

    let transaction = CliTransaction::new_signed_with_payer(
        &ixs,
        &compute_budget,
        Some(&authority_pubkey),
        &[&authority_keypair],
        blockhash,
    );

    if args.transaction_parameters.print_tx {
        print_base58_tx(&ixs)
    } else {
        let signature = client
            .send_and_confirm_cli_transaction_with_spinner(&transaction)
            .await?;

        println!("✅ DirectedStakeMeta initialized successfully!");
        println!("  Transaction signature: {signature}");
        println!("  DirectedStakeMeta account: {directed_stake_meta_pda}");
    }

    Ok(())
}

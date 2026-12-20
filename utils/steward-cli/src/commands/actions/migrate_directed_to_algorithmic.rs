use crate::utils::cli_transaction::{CliTransaction, RpcClientExt};
use std::sync::Arc;

use anchor_lang::{InstructionData, ToAccountMetas};
use anyhow::Result;
use clap::Parser;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_program::instruction::Instruction;
#[allow(deprecated)]
use solana_sdk::{pubkey::Pubkey, signature::read_keypair_file, signer::Signer};
use stakenet_sdk::utils::{
    accounts::{get_all_steward_accounts, get_directed_stake_meta_address},
    transactions::print_base58_tx,
};

use crate::commands::command_args::PermissionedParameters;

#[derive(Parser)]
#[command(about = "Migrate directed stake to algorithmic stake")]
pub struct MigrateDirectedToAlgorithmic {
    #[command(flatten)]
    permissioned_parameters: PermissionedParameters,
}

pub async fn command_migrate_directed_to_algorithmic(
    args: MigrateDirectedToAlgorithmic,
    client: &Arc<RpcClient>,
    program_id: Pubkey,
) -> Result<()> {
    // Creates config account
    let authority = Arc::new(
        read_keypair_file(args.permissioned_parameters.authority_keypair_path)
            .expect("Failed reading keypair file ( Payer )"),
    );

    let steward_config = args.permissioned_parameters.steward_config;
    let steward_accounts = get_all_steward_accounts(client, &program_id, &steward_config).await?;
    let directed_stake_meta =
        get_directed_stake_meta_address(&steward_accounts.config_address, &program_id);

    let ix = Instruction {
        program_id,
        accounts: jito_steward::accounts::MigrateDirectedToAlgorithmic {
            config: steward_config,
            directed_stake_meta,
            authority: authority.pubkey(),
        }
        .to_account_metas(None),
        data: jito_steward::instruction::MigrateDirectedToAlgorithmic {}.data(),
    };

    let blockhash = client.get_latest_blockhash().await?;

    let compute_budget = args
        .permissioned_parameters
        .transaction_parameters
        .compute_budget();
    let ixs = vec![ix];

    let transaction = CliTransaction::new_signed_with_payer(
        &ixs,
        &compute_budget,
        Some(&authority.pubkey()),
        &[&authority],
        blockhash,
    );

    if args.permissioned_parameters.transaction_parameters.print_tx {
        print_base58_tx(&ixs)
    } else {
        let signature = client
            .send_and_confirm_cli_transaction_with_spinner(&transaction)
            .await?;

        println!("Signature: {signature}");
    }

    Ok(())
}

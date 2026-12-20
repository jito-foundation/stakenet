use crate::utils::cli_transaction::{CliTransaction, RpcClientExt};
use std::sync::Arc;

use anyhow::Result;
use solana_client::nonblocking::rpc_client::RpcClient;

use solana_sdk::{pubkey::Pubkey, signature::read_keypair_file, signer::Signer};
use spl_stake_pool::instruction::set_staker;

use crate::commands::command_args::SetStaker;

use crate::utils::transactions::maybe_print_tx;
use stakenet_sdk::utils::accounts::get_all_steward_accounts;

pub async fn command_set_staker(
    args: SetStaker,
    client: &Arc<RpcClient>,
    program_id: Pubkey,
) -> Result<()> {
    // Creates config account
    let authority = read_keypair_file(args.permissioned_parameters.authority_keypair_path)
        .expect("Failed reading keypair file ( Authority )");

    let all_steward_accounts = get_all_steward_accounts(
        client,
        &program_id,
        &args.permissioned_parameters.steward_config,
    )
    .await?;

    let set_staker_ix = set_staker(
        &spl_stake_pool::id(),
        &all_steward_accounts.stake_pool_address,
        &authority.pubkey(),
        &all_steward_accounts.state_address,
    );

    let blockhash = client.get_latest_blockhash().await?;

    let compute_budget = args
        .permissioned_parameters
        .transaction_parameters
        .compute_budget();
    let ixs = vec![set_staker_ix];

    let transaction = CliTransaction::new_signed_with_payer(
        &ixs,
        &compute_budget,
        Some(&authority.pubkey()),
        &[&authority],
        blockhash,
    );

    if !maybe_print_tx(&ixs, &args.permissioned_parameters.transaction_parameters) {
        let signature = client
            .send_and_confirm_cli_transaction_with_spinner(&transaction)
            .await?;

        println!("Signature: {signature}");
    }

    Ok(())
}

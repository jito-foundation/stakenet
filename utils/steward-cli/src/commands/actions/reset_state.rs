use crate::utils::cli_transaction::{CliTransaction, RpcClientExt};
use std::sync::Arc;

use anchor_lang::{InstructionData, ToAccountMetas};
use anyhow::Result;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_program::instruction::Instruction;

use solana_sdk::{pubkey::Pubkey, signature::read_keypair_file, signer::Signer};

use crate::commands::command_args::ResetState;
use stakenet_sdk::utils::{accounts::get_all_steward_accounts, transactions::print_base58_tx};

pub async fn command_reset_state(
    args: ResetState,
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

    let ix = Instruction {
        program_id,
        accounts: jito_steward::accounts::ResetStewardState {
            state_account: all_steward_accounts.state_address,
            config: args.permissioned_parameters.steward_config,
            stake_pool: all_steward_accounts.stake_pool_address,
            validator_list: all_steward_accounts.validator_list_address,
            authority: authority.pubkey(),
        }
        .to_account_metas(None),
        data: jito_steward::instruction::ResetStewardState {}.data(),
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

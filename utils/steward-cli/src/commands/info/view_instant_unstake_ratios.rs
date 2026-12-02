use std::sync::Arc;

use anchor_lang::AccountDeserialize;
use anyhow::Result;
use jito_steward::constants::TVC_ACTIVATION_EPOCH;
use serde::{Deserialize, Serialize};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::{account::Account, native_token::lamports_to_sol, pubkey::Pubkey};
use stakenet_sdk::utils::accounts::{
    get_all_steward_accounts, get_cluster_history_address, get_validator_history_address,
};
use validator_history::{ClusterHistory, EpochCreditsRatio, ValidatorHistory};

use crate::commands::command_args::ViewInstantUnstakeRatios;

/// JitoSOL stake delegated to a validator by the pool
#[derive(Serialize, Deserialize, Debug)]
pub struct ValidatorStake {
    /// Lamports in the validator's active stake account
    pub active_lamports: u64,

    /// Active stake in SOL
    pub active_sol: f64,

    /// Lamports in the validator's transient stake account
    pub transient_lamports: u64,

    /// Transient stake in SOL
    pub transient_sol: f64,

    /// Active + transient lamports
    pub total_lamports: u64,

    /// Active + transient stake in SOL
    pub total_sol: f64,
}

impl ValidatorStake {
    fn new(active_lamports: u64, transient_lamports: u64) -> Self {
        let total_lamports = active_lamports.saturating_add(transient_lamports);
        Self {
            active_lamports,
            active_sol: lamports_to_sol(active_lamports),
            transient_lamports,
            transient_sol: lamports_to_sol(transient_lamports),
            total_lamports,
            total_sol: lamports_to_sol(total_lamports),
        }
    }
}

/// The delinquency ratio for a single validator, as `compute_instant_unstake` would see it.
#[derive(Serialize, Deserialize, Debug)]
pub struct ValidatorRatio {
    /// Validator's vote account
    pub vote_account: String,

    /// Index in the steward validator list
    pub steward_list_index: usize,

    /// The epoch the ratio was measured over. Under alpenglow this is the previous epoch,
    /// because rewards aren't paid until an epoch ends.
    pub measured_epoch: u16,

    /// `reward_lamports / expected_lamports` for the measured epoch. `None` when the epoch is
    /// unscorable (missing inputs, or the alpenglow migration epoch).
    pub ratio: Option<f64>,

    /// Why the ratio is absent, when it is
    pub unscorable_reason: Option<String>,

    /// Whether this ratio is below `instant_unstake_delinquency_threshold_ratio`, i.e. whether
    /// the delinquency check would flag this validator for instant unstake.
    pub would_instant_unstake: bool,

    /// Whether the validator is currently flagged in the on-chain instant unstake bitmask
    pub is_instant_unstake_onchain: bool,

    /// JitoSOL stake delegated to this validator, from the stake pool's validator list
    pub stake: ValidatorStake,
}

/// Summary statistics across all scorable validators
#[derive(Serialize, Deserialize, Debug)]
pub struct RatioSummary {
    /// Total validators listed
    pub total: usize,

    /// Validators with a computable ratio
    pub scored: usize,

    /// Validators whose epoch was unscorable
    pub unscorable: usize,

    /// Validators below the threshold
    pub below_threshold: usize,

    /// Total JitoSOL stake (active + transient) held by validators below the threshold.
    /// This is the stake exposed to instant unstake by the delinquency check.
    pub below_threshold_stake_lamports: u64,

    /// Stake at risk, in SOL
    pub below_threshold_stake_sol: f64,

    /// Total JitoSOL stake (active + transient) across all validators listed
    pub total_stake_lamports: u64,

    /// Total stake, in SOL
    pub total_stake_sol: f64,

    /// The threshold ratios are compared against
    pub threshold: f64,

    /// Lowest observed ratio
    pub min_ratio: Option<f64>,

    /// Median observed ratio
    pub median_ratio: Option<f64>,

    /// Highest observed ratio
    pub max_ratio: Option<f64>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct InstantUnstakeRatiosOutput {
    /// The epoch the steward considers current
    pub current_epoch: u16,

    /// The epoch the ratios were measured over
    pub measured_epoch: u16,

    /// Whether the cluster is on alpenglow for the current epoch
    pub is_alpenglow: bool,

    /// Summary statistics
    pub summary: RatioSummary,

    /// Per-validator ratios
    pub validators: Vec<ValidatorRatio>,
}

/// Recomputes the instant-unstake delinquency ratio for every validator in the pool.
///
/// The ratio is never persisted on-chain: `compute_instant_unstake` derives it inside the
/// instruction and stores only the resulting boolean in the `instant_unstake` bitmask. This
/// command reproduces the computation from `ValidatorHistory` and `ClusterHistory` so the
/// underlying distribution, and the JitoSOL stake exposed to it, can be inspected.
pub async fn command_view_instant_unstake_ratios(
    args: ViewInstantUnstakeRatios,
    client: &Arc<RpcClient>,
    program_id: Pubkey,
) -> Result<()> {
    let steward_config = args.view_parameters.steward_config;

    if !args.view_parameters.print_json {
        println!("Fetching a lot of accounts, please use a custom RPC for better performance");
    }

    let all_steward_accounts = get_all_steward_accounts(client, &program_id, &steward_config)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to fetch steward accounts: {e}"))?;

    let validator_history_program_id = validator_history::id();

    let cluster_history_address = get_cluster_history_address(&validator_history_program_id);
    let cluster_history_raw = client.get_account(&cluster_history_address).await?;
    let cluster_history =
        ClusterHistory::try_deserialize(&mut cluster_history_raw.data.as_slice())?;

    let epoch_info = client.get_epoch_info().await?;
    let slots_per_epoch = epoch_info.slots_in_epoch;
    let current_epoch = args.epoch.unwrap_or(epoch_info.epoch as u16);

    let params = &all_steward_accounts.config_account.parameters;
    let threshold = params.instant_unstake_delinquency_threshold_ratio;
    let migration_epoch = params.alpenglow_migration_epoch();
    let is_alpenglow = params.is_alpenglow_epoch(current_epoch);

    // Alpenglow measures the previous epoch, because rewards aren't paid until an epoch ends.
    let measured_epoch = current_epoch.saturating_sub(1);

    let vote_accounts: Vec<Pubkey> = all_steward_accounts
        .validator_list_account
        .validators
        .iter()
        .map(|validator| validator.vote_account_address)
        .collect();

    // JitoSOL stake delegated by the pool, in validator list order
    let stakes: Vec<ValidatorStake> = all_steward_accounts
        .validator_list_account
        .validators
        .iter()
        .map(|validator| {
            ValidatorStake::new(
                u64::from(validator.active_stake_lamports),
                u64::from(validator.transient_stake_lamports),
            )
        })
        .collect();

    let history_addresses: Vec<Pubkey> = vote_accounts
        .iter()
        .map(|vote_account| {
            get_validator_history_address(vote_account, &validator_history_program_id)
        })
        .collect();

    let mut raw_history_accounts: Vec<Option<Account>> =
        Vec::with_capacity(history_addresses.len());
    for chunk in history_addresses.chunks(100) {
        raw_history_accounts.extend(client.get_multiple_accounts(chunk).await?);
    }

    let state = &all_steward_accounts.state_account.state;

    let mut validators: Vec<ValidatorRatio> = Vec::with_capacity(vote_accounts.len());

    for (index, (vote_account, raw_account)) in vote_accounts
        .iter()
        .zip(raw_history_accounts.into_iter())
        .enumerate()
    {
        let is_instant_unstake_onchain = state.instant_unstake.get_unsafe(index);
        let stake = ValidatorStake::new(
            stakes[index].active_lamports,
            stakes[index].transient_lamports,
        );

        let Some(raw_account) = raw_account else {
            validators.push(ValidatorRatio {
                vote_account: vote_account.to_string(),
                steward_list_index: index,
                measured_epoch,
                ratio: None,
                unscorable_reason: Some("no ValidatorHistory account".to_string()),
                would_instant_unstake: false,
                is_instant_unstake_onchain,
                stake,
            });
            continue;
        };

        let validator_history =
            match ValidatorHistory::try_deserialize(&mut raw_account.data.as_slice()) {
                Ok(history) => history,
                Err(_) => {
                    validators.push(ValidatorRatio {
                        vote_account: vote_account.to_string(),
                        steward_list_index: index,
                        measured_epoch,
                        ratio: None,
                        unscorable_reason: Some(
                            "failed to deserialize ValidatorHistory".to_string(),
                        ),
                        would_instant_unstake: false,
                        is_instant_unstake_onchain,
                        stake,
                    });
                    continue;
                }
            };

        // Mirrors `calculate_instant_unstake_delinquency` for the alpenglow branch.
        let ratios = validator_history.history.epoch_credits_ratio_range(
            &cluster_history,
            measured_epoch,
            measured_epoch,
            TVC_ACTIVATION_EPOCH,
            slots_per_epoch,
            migration_epoch,
        );

        let (ratio, unscorable_reason) = match ratios.first() {
            Some(&EpochCreditsRatio::Scored(ratio)) => (Some(ratio), None),
            _ => (
                None,
                Some(if measured_epoch == migration_epoch {
                    "alpenglow migration epoch".to_string()
                } else {
                    "missing inputs".to_string()
                }),
            ),
        };

        validators.push(ValidatorRatio {
            vote_account: vote_account.to_string(),
            steward_list_index: index,
            measured_epoch,
            ratio,
            unscorable_reason,
            would_instant_unstake: ratio.is_some_and(|r| r < threshold),
            is_instant_unstake_onchain,
            stake,
        });
    }

    if let Some(max) = args.max_ratio {
        validators.retain(|v| v.ratio.is_some_and(|r| r <= max));
    }

    if let Some(min_stake_sol) = args.min_stake_sol {
        validators.retain(|v| v.stake.total_sol >= min_stake_sol);
    }

    if args.sort_by_stake {
        // Largest stake first
        validators.sort_by(|a, b| b.stake.total_lamports.cmp(&a.stake.total_lamports));
    } else {
        // Worst ratio first; unscorable entries sort to the end.
        validators.sort_by(|a, b| match (a.ratio, b.ratio) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
    }

    let mut sorted_ratios: Vec<f64> = validators.iter().filter_map(|v| v.ratio).collect();
    sorted_ratios.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let median_ratio = if sorted_ratios.is_empty() {
        None
    } else {
        Some(sorted_ratios[sorted_ratios.len() / 2])
    };

    let below_threshold_stake_lamports = validators
        .iter()
        .filter(|v| v.would_instant_unstake)
        .fold(0u64, |sum, v| sum.saturating_add(v.stake.total_lamports));

    let total_stake_lamports = validators
        .iter()
        .fold(0u64, |sum, v| sum.saturating_add(v.stake.total_lamports));

    let summary = RatioSummary {
        total: validators.len(),
        scored: sorted_ratios.len(),
        unscorable: validators.len() - sorted_ratios.len(),
        below_threshold: validators
            .iter()
            .filter(|v| v.would_instant_unstake)
            .count(),
        below_threshold_stake_lamports,
        below_threshold_stake_sol: lamports_to_sol(below_threshold_stake_lamports),
        total_stake_lamports,
        total_stake_sol: lamports_to_sol(total_stake_lamports),
        threshold,
        min_ratio: sorted_ratios.first().copied(),
        median_ratio,
        max_ratio: sorted_ratios.last().copied(),
    };

    let output = InstantUnstakeRatiosOutput {
        current_epoch,
        measured_epoch,
        is_alpenglow,
        summary,
        validators,
    };

    if args.view_parameters.print_json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        _print_ratios(&output);
    }

    Ok(())
}

fn _print_ratios(output: &InstantUnstakeRatiosOutput) {
    println!("\n---------- INSTANT UNSTAKE DELINQUENCY RATIOS ----------");
    println!("Current Epoch: {}", output.current_epoch);
    println!("Measured Over Epoch: {}", output.measured_epoch);
    println!(
        "Era: {}",
        if output.is_alpenglow {
            "alpenglow (ratio = reward_lamports / expected_lamports, 1.0 = par)"
        } else {
            "tower (ratio = vote credit rate / block rate)"
        }
    );

    if !output.is_alpenglow {
        println!(
            "\nNOTE: the cluster is still on tower for this epoch, so instant unstake uses the\n\
             current epoch's vote credit rate, not the alpenglow ratio shown here."
        );
    }

    let summary = &output.summary;
    println!("\nThreshold: {:.4}", summary.threshold);
    println!("Validators Listed: {}", summary.total);
    println!("Scored: {}", summary.scored);
    println!("Unscorable: {}", summary.unscorable);
    println!("Below Threshold: {}", summary.below_threshold);
    println!(
        "Total JitoSOL Staked: {} lamports ({:.2} ◎)",
        summary.total_stake_lamports, summary.total_stake_sol
    );
    println!(
        "Stake At Risk (below threshold): {} lamports ({:.2} ◎){}",
        summary.below_threshold_stake_lamports,
        summary.below_threshold_stake_sol,
        if summary.total_stake_lamports > 0 {
            format!(
                " — {:.2}% of listed stake",
                summary.below_threshold_stake_lamports as f64 / summary.total_stake_lamports as f64
                    * 100.
            )
        } else {
            String::new()
        }
    );

    match (summary.min_ratio, summary.median_ratio, summary.max_ratio) {
        (Some(min), Some(median), Some(max)) => {
            println!("Min / Median / Max Ratio: {min:.6} / {median:.6} / {max:.6}");
        }
        _ => println!("Min / Median / Max Ratio: n/a (no scorable validators)"),
    }

    println!(
        "\n{:<46} {:>12} {:>16} {:>14}  {:>7}  {:>8}",
        "Vote Account", "Ratio", "Active (◎)", "Transient (◎)", "Flagged", "On-chain"
    );
    println!("{}", "-".repeat(112));

    for validator in &output.validators {
        let ratio = match validator.ratio {
            Some(ratio) => format!("{ratio:.6}"),
            None => validator
                .unscorable_reason
                .clone()
                .unwrap_or_else(|| "unscorable".to_string()),
        };

        println!(
            "{:<46} {:>12} {:>16.2} {:>14.2}  {:>7}  {:>8}",
            validator.vote_account,
            ratio,
            validator.stake.active_sol,
            validator.stake.transient_sol,
            if validator.would_instant_unstake {
                "YES"
            } else {
                "-"
            },
            if validator.is_instant_unstake_onchain {
                "YES"
            } else {
                "-"
            },
        );
    }

    println!("--------------------------------------------------------\n");
}

use crate::DirectedStakeMeta;
use crate::{
    constants::{MAX_ALLOC_BYTES, MAX_VALIDATORS},
    errors::StewardError,
    state::Config,
    utils::get_validator_list,
};
use anchor_lang::prelude::*;

fn is_initialized(account_info: &AccountInfo) -> bool {
    // Checks position of is_initialized byte in account data
    account_info.data_len() >= DirectedStakeMeta::SIZE
        && account_info.data.borrow()[DirectedStakeMeta::IS_INITIALIZED_BYTE_POSITION] != 0
}

fn get_realloc_size(account_info: &AccountInfo) -> Result<usize> {
    let account_size = account_info.data_len();

    if account_size < DirectedStakeMeta::SIZE {
        Ok(DirectedStakeMeta::SIZE.min(
            account_size
                .checked_add(MAX_ALLOC_BYTES)
                .ok_or(StewardError::ArithmeticError)?,
        ))
    } else {
        Ok(account_size)
    }
}

#[derive(Accounts)]
pub struct ReallocDirectedStakeMeta<'info> {
    #[account(
        mut,
        realloc = get_realloc_size(directed_stake_meta.as_ref())?,
        realloc::payer = signer,
        realloc::zero = false,
        seeds = [DirectedStakeMeta::SEED, config.key().as_ref()],
        bump
    )]
    pub directed_stake_meta: AccountLoader<'info, DirectedStakeMeta>,

    pub config: AccountLoader<'info, Config>,

    /// CHECK: We check against the Config
    #[account(address = get_validator_list(&config)?)]
    pub validator_list: AccountInfo<'info>,

    pub system_program: Program<'info, System>,

    #[account(mut)]
    pub signer: Signer<'info>,
}

pub fn handler(ctx: Context<ReallocDirectedStakeMeta>) -> Result<()> {
    let account_size = ctx.accounts.directed_stake_meta.as_ref().data_len();
    if account_size >= DirectedStakeMeta::SIZE
        && !is_initialized(ctx.accounts.directed_stake_meta.as_ref())
    {
        let mut stake_meta = ctx.accounts.directed_stake_meta.load_mut()?;
        // Initialize the targets array when the account reaches full size
        let default_target = crate::state::directed_stake::DirectedStakeTarget {
            vote_pubkey: Pubkey::default(),
            total_target_lamports: 0,
            total_staked_lamports: 0,
            target_last_updated_epoch: 0,
            staked_last_updated_epoch: 0,
            _padding0: [0; 32],
        };
        stake_meta.targets = [default_target; MAX_VALIDATORS];
        stake_meta.directed_stake_lamports = [0; MAX_VALIDATORS];
        stake_meta.directed_stake_meta_indices = [u64::MAX; MAX_VALIDATORS];
        stake_meta.is_initialized = true.into();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    /// Runs `is_initialized` against raw account data populated through the real struct layout
    fn check_is_initialized(initialized: bool, first_vote_pubkey: Pubkey) -> bool {
        // u64-backed so the struct is correctly aligned after the 8-byte discriminator
        let mut words = vec![0u64; DirectedStakeMeta::SIZE.div_ceil(size_of::<u64>())];
        let data = &mut bytemuck::cast_slice_mut::<u64, u8>(&mut words)[..DirectedStakeMeta::SIZE];

        let meta: &mut DirectedStakeMeta = bytemuck::from_bytes_mut(&mut data[8..]);
        meta.is_initialized = initialized.into();
        meta.targets[0].vote_pubkey = first_vote_pubkey;

        let key = Pubkey::new_unique();
        let owner = crate::id();
        let mut lamports = 0;
        let account_info =
            AccountInfo::new(&key, false, true, &mut lamports, data, &owner, false, 0);
        is_initialized(&account_info)
    }

    #[test]
    fn test_is_initialized_byte_position() {
        // Pinned to the deployed account layout: discriminator + two u64s + padding0
        assert_eq!(DirectedStakeMeta::IS_INITIALIZED_BYTE_POSITION, 87);
    }

    #[test]
    fn test_is_initialized_ignores_first_target() {
        // Byte 23 of the first vote pubkey was previously misread as is_initialized
        let mut zero_byte_pubkey = [0xff; 32];
        zero_byte_pubkey[23] = 0;

        for vote_pubkey in [zero_byte_pubkey, [0xff; 32], [0; 32]] {
            assert!(check_is_initialized(true, vote_pubkey.into()));
            assert!(!check_is_initialized(false, vote_pubkey.into()));
        }
    }
}

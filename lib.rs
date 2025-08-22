#![cfg_attr(not(feature = "std"), no_std, no_main)]

#[ink::contract]
mod ink_multisig_contract {
    use ink::storage::Mapping;
    use ink::U256;
    use ink::{prelude::vec::Vec, prelude::string::String, H160};
    use scale::{Encode, Decode};
    use ink::storage::traits::StorageLayout;

    type Name = String;
    type TxId = u32;

    /// Transaction type
    #[derive(Encode, Decode, Clone, Debug, PartialEq, Eq)]
    #[cfg_attr(feature = "std", derive(scale_info::TypeInfo, StorageLayout))]
    pub enum TxType {
        Native,
        PSP22(H160), // ERC20/PSP22 token contract address
    }

    /// Transaction
    #[derive(Encode, Decode, Clone, Debug)]
    #[cfg_attr(feature = "std", derive(scale_info::TypeInfo, StorageLayout))]
    pub struct Transaction {
        id: TxId,
        tx_type: TxType,
        to: H160,
        value: U256,
        executed: bool,
        approvals: u32,
    }

    #[ink(storage)]
    pub struct InkMultisigContract {
        owners: Mapping<Name, H160>,
        owner_list: Vec<H160>,
        required_signatures: u32,
        transactions: Mapping<TxId, Transaction>,
        transaction_count: TxId,
        approvals: Mapping<(TxId, H160), bool>,
        native_balances: Mapping<H160, U256>, // Escrow for native tokens
    }

    #[ink(event)]
    pub struct TransactionSubmitted {
        #[ink(topic)]
        tx_id: TxId,
        tx_type: TxType,
        to: H160,
        value: U256,
    }

    #[ink(event)]
    pub struct TransactionApproved {
        #[ink(topic)]
        tx_id: TxId,
        owner: H160,
        approvals: u32,
    }

    #[ink(event)]
    pub struct TransactionExecuted {
        #[ink(topic)]
        tx_id: TxId,
        executed: bool,
    }

    impl InkMultisigContract {
        /// Constructor
        #[ink(constructor)]
        pub fn new(owners: Vec<(Name, H160)>, required_signatures: u32) -> Self {
            let mut instance = Self {
                owners: Mapping::default(),
                owner_list: Vec::new(),
                required_signatures,
                transactions: Mapping::default(),
                transaction_count: 0,
                approvals: Mapping::default(),
                native_balances: Mapping::default(),
            };

            for (name, addr) in owners.into_iter() {
                instance.owners.insert(name, &addr);
                instance.owner_list.push(addr);
            }

            instance
        }

        /// Deposit native tokens into contract
        #[ink(message, payable)]
        pub fn deposit_native(&mut self) {
            let caller = self.env().caller();
            let value = self.env().transferred_value();
            let current = self.native_balances.get(caller).unwrap_or(U256::from(0));
            self.native_balances.insert(caller, &(current + value));
        }

        /// Submit transaction and auto-approve by sender
        #[ink(message)]
        pub fn submit_transaction(&mut self, tx_type: TxType, to: H160, value: U256) -> TxId {
            let caller = self.env().caller();

            // Only owners can submit
            assert!(self.owner_list.contains(&caller), "Only owners can submit");

            // Lock funds for Native tokens
            if let TxType::Native = tx_type {
                let deposited = self.native_balances.get(caller).unwrap_or(U256::from(0));
                assert!(deposited >= value, "Insufficient deposited native tokens");
                self.native_balances.insert(caller, &(deposited - value));
            }

            // Pull PSP22 tokens into contract (requires prior approve)
            if let TxType::PSP22(token_addr) = tx_type.clone() {
                use ink::env::call::{build_call, ExecutionInput, Selector};
                let result = build_call::<ink::env::DefaultEnvironment>()
                    .call(token_addr.into())
                    .exec_input(
                        ExecutionInput::new(Selector::new([0xa9, 0x05, 0x9c, 0xbb])) // transfer_from
                            .push_arg(caller)               // from
                            .push_arg(self.env().account_id()) // to contract
                            .push_arg(value),
                    )
                    .returns::<Result<(), ()>>()
                    .invoke();
                assert!(result.is_ok(), "PSP22 transfer failed");
            }

            let tx_id = self.transaction_count;
            let tx = Transaction {
                id: tx_id,
                tx_type: tx_type.clone(),
                to,
                value,
                executed: false,
                approvals: 1, // auto-approve submitter
            };

            self.transactions.insert(tx_id, &tx);
            self.approvals.insert((tx_id, caller), &true);
            self.transaction_count += 1;

            self.env().emit_event(TransactionSubmitted { tx_id, tx_type: tx_type.clone(), to, value });
            self.env().emit_event(TransactionApproved { tx_id, owner: caller, approvals: 1 });

            if tx.approvals >= self.required_signatures {
                self.execute_transaction_internal(tx_id);
            }

            tx_id
        }

        /// Approve transaction
        #[ink(message)]
        pub fn approve_transaction(&mut self, tx_id: TxId) -> bool {
            let caller = self.env().caller();

            let mut tx = match self.transactions.get(tx_id) {
                Some(t) => t,
                None => return false,
            };

            if !self.owner_list.contains(&caller) || self.approvals.get((tx_id, caller)).unwrap_or(false) {
                return false;
            }

            self.approvals.insert((tx_id, caller), &true);
            tx.approvals += 1;
            self.transactions.insert(tx_id, &tx);

            self.env().emit_event(TransactionApproved { tx_id, owner: caller, approvals: tx.approvals });

            if tx.approvals >= self.required_signatures {
                self.execute_transaction_internal(tx_id);
            }

            true
        }

        /// Internal transaction execution
        fn execute_transaction_internal(&mut self, tx_id: TxId) -> bool {
            let mut tx = match self.transactions.get(tx_id) {
                Some(t) => t,
                None => return false,
            };

            if tx.executed || tx.approvals < self.required_signatures {
                return false;
            }

            let success = match tx.tx_type.clone() {
                TxType::Native => {
                    self.env().transfer(tx.to, tx.value).is_ok()
                }
                TxType::PSP22(token_addr) => {
                    use ink::env::call::{build_call, ExecutionInput, Selector};
                    build_call::<ink::env::DefaultEnvironment>()
                        .call(token_addr.into())
                        .exec_input(
                            ExecutionInput::new(Selector::new([0x0f,0x0b,0x0c,0x01])) // PSP22 transfer
                                .push_arg(tx.to)
                                .push_arg(tx.value),
                        )
                        .returns::<Result<(), ()>>()
                        .invoke()
                        .is_ok()
                }
            };

            if success {
                tx.executed = true;
                self.transactions.insert(tx_id, &tx);
                self.env().emit_event(TransactionExecuted { tx_id, executed: true });
                true
            } else {
                false
            }
        }

        /// Revert transaction (only if not executed)
        #[ink(message)]
        pub fn revert_transaction(&mut self, tx_id: TxId) -> bool {
            let caller = self.env().caller();

            let tx = match self.transactions.get(tx_id) {
                Some(t) => t,
                None => return false,
            };

            if tx.executed || !self.approvals.get((tx_id, caller)).unwrap_or(false) {
                return false;
            }

            let success = match tx.tx_type {
                TxType::Native => self.env().transfer(caller, tx.value).is_ok(),
                TxType::PSP22(token_addr) => {
                    use ink::env::call::{build_call, ExecutionInput, Selector};
                    build_call::<ink::env::DefaultEnvironment>()
                        .call(token_addr.into())
                        .exec_input(
                            ExecutionInput::new(Selector::new([0x0f,0x0b,0x0c,0x01]))
                                .push_arg(caller)
                                .push_arg(tx.value),
                        )
                        .returns::<Result<(), ()>>()
                        .invoke()
                        .is_ok()
                }
            };

            if success {
                self.transactions.remove(tx_id);
                self.approvals.remove((tx_id, caller));
                true
            } else {
                false
            }
        }

        /// Queries
        #[ink(message)]
        pub fn get_transaction(&self, tx_id: TxId) -> Option<Transaction> {
            self.transactions.get(tx_id)
        }

        #[ink(message)]
        pub fn is_approved(&self, tx_id: TxId, owner: H160) -> bool {
            self.approvals.get((tx_id, owner)).unwrap_or(false)
        }

        #[ink(message)]
        pub fn get_owners(&self) -> Vec<H160> {
            self.owner_list.clone()
        }

        #[ink(message)]
        pub fn get_required_signatures(&self) -> u32 {
            self.required_signatures
        }

        #[ink(message)]
        pub fn get_transaction_count(&self) -> TxId {
            self.transaction_count
        }
    }
}

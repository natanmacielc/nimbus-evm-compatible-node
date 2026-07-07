Technical Assessment: EVM Compatible Node

   Create an EVM compatible node.

   Requirements

   1. JSON-RPC Server
     •  Expose an HTTP JSON-RPC server implementing at minimum:
       •  eth_sendRawTransaction
       •  eth_getBlockByNumber
       •  eth_getBlockByHash
       •  eth_getTransactionReceipt
       •  eth_getBalance
       •  eth_call
     •  The server should accept and respond following the Ethereum JSON-RPC specification

   2. EVM Execution
     •  Support contract deployment and interaction
     •  Correctly persist contract bytecode and storage slots
     •  Mine blocks

   3. Storage
     •  Persist blocks, transactions, receipts, and state to disk
     •  State should survive node restarts
     •  Maintain account balances, nonces, contract code, and storage slots

   4. Automated Tests
     •  At minimum: a test that deploys a contract, interacts with it, mines a block, and verifies the receipt and updated state

   5. Bonus: Node Distribution
     •  Support connecting multiple node instances into a network
     •  Replicate blocks and state across connected nodes

    6. Bonus (harder): Parallel execution
     •  Support parallel contract transaction execution and persistence in a single node (and optionally distributed across several nodes)
     •  Deal with R/W conflicts and validate that the state is consistent
     •  Write a benchmark showing improved transaction throughput achieved by parallelization

   Evaluation Criteria

   •  Working, functional application by the end of the assessment
   •  Priority management: ability to scope and deliver a working solution over incomplete features
   •  Code organization and quality

   Additional Notes

   •  Feel free to clarify requirements before starting
   •  You can use any libraries you with, including evm executors (eg. revm for rust)
   •  Prioritize the quality in each feature over doing more at a low quality

// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

/// @title JobEscrow — reference build: escrow for off-chain compute jobs.
/// A requester funds a job; an authorized settler releases payment to the
/// provider once the delivered result matches the committed output hash;
/// after the deadline an unsettled job can be refunded. Each job settles
/// at most once (release XOR refund).
contract JobEscrow {
    enum Status { None, Funded, Released, Refunded }

    struct Job {
        address requester;
        address provider;
        uint128 amount;
        uint64 deadline;
        Status status;
        bytes32 expectedHash;
    }

    address public immutable settler;
    uint256 public totalLocked;
    mapping(bytes32 => Job) public jobs;

    event Funded(bytes32 indexed jobId, address indexed requester, address indexed provider, uint256 amount, uint64 deadline, bytes32 expectedHash);
    event Released(bytes32 indexed jobId, address indexed provider, uint256 amount, bytes32 resultHash);
    event Refunded(bytes32 indexed jobId, address indexed requester, uint256 amount);

    error NotSettler();
    error JobExists();
    error NotFunded();
    error ZeroAmount();
    error BadProvider();
    error DeadlineInPast();
    error HashMismatch();
    error DeadlineNotReached();
    error TransferFailed();

    constructor(address settler_) {
        settler = settler_;
    }

    function fund(bytes32 jobId, address provider, uint64 deadline, bytes32 expectedHash) external payable {
        if (msg.value == 0) revert ZeroAmount();
        if (provider == address(0)) revert BadProvider();
        if (deadline <= block.timestamp) revert DeadlineInPast();
        if (jobs[jobId].status != Status.None) revert JobExists();
        jobs[jobId] = Job(msg.sender, provider, uint128(msg.value), deadline, Status.Funded, expectedHash);
        totalLocked += msg.value;
        emit Funded(jobId, msg.sender, provider, msg.value, deadline, expectedHash);
    }

    /// Release payment to the provider. The result hash must match the
    /// committed hash, so the contract independently re-checks what the
    /// off-chain verifier accepted.
    function release(bytes32 jobId, bytes32 resultHash) external {
        if (msg.sender != settler) revert NotSettler();
        Job storage j = jobs[jobId];
        if (j.status != Status.Funded) revert NotFunded();
        if (resultHash != j.expectedHash) revert HashMismatch();
        j.status = Status.Released;
        uint256 amt = j.amount;
        totalLocked -= amt;
        emit Released(jobId, j.provider, amt, resultHash);
        (bool ok,) = j.provider.call{value: amt}("");
        if (!ok) revert TransferFailed();
    }

    /// After the deadline, anyone may return an unsettled job's funds to its requester.
    function refund(bytes32 jobId) external {
        Job storage j = jobs[jobId];
        if (j.status != Status.Funded) revert NotFunded();
        if (block.timestamp <= j.deadline) revert DeadlineNotReached();
        j.status = Status.Refunded;
        uint256 amt = j.amount;
        totalLocked -= amt;
        emit Refunded(jobId, j.requester, amt);
        (bool ok,) = j.requester.call{value: amt}("");
        if (!ok) revert TransferFailed();
    }

    function statusOf(bytes32 jobId) external view returns (Status) {
        return jobs[jobId].status;
    }
}

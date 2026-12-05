// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";
import {JobEscrow} from "../src/JobEscrow.sol";

/// Random sequences of fund / release / refund / time warps, including
/// repeated attempts on the same job.
contract Handler is Test {
    JobEscrow public esc;
    address public settler;
    bytes32[] public ids;
    mapping(bytes32 => uint256) public settleCount;
    uint256 public ghostFunded;
    uint256 public ghostPaidOut;

    constructor(JobEscrow e, address s) {
        esc = e;
        settler = s;
    }

    function fund(uint256 seed, uint96 amt) external {
        amt = uint96(bound(amt, 1, 10 ether));
        bytes32 id = keccak256(abi.encode(seed % 64));
        if (esc.statusOf(id) != JobEscrow.Status.None) return;
        address req = address(uint160(uint256(keccak256(abi.encode("req", seed % 8))) | 1));
        vm.deal(req, amt);
        vm.prank(req);
        esc.fund{value: amt}(id, address(0xCAFE), uint64(block.timestamp + 1 days), keccak256(abi.encode(id)));
        ids.push(id);
        ghostFunded += amt;
    }

    function release(uint256 i, bool correctHash) external {
        if (ids.length == 0) return;
        bytes32 id = ids[i % ids.length];
        bytes32 h = correctHash ? keccak256(abi.encode(id)) : bytes32(uint256(1));
        (,, uint128 amount,,,) = esc.jobs(id);
        vm.prank(settler);
        try esc.release(id, h) { settleCount[id]++; ghostPaidOut += amount; } catch {}
    }

    function refund(uint256 i) external {
        if (ids.length == 0) return;
        bytes32 id = ids[i % ids.length];
        (,, uint128 amount,,,) = esc.jobs(id);
        try esc.refund(id) { settleCount[id]++; ghostPaidOut += amount; } catch {}
    }

    function warp(uint32 dt) external {
        vm.warp(block.timestamp + bound(dt, 0, 2 days));
    }

    function idsLength() external view returns (uint256) { return ids.length; }
}

contract JobEscrowInvariant is Test {
    JobEscrow esc;
    Handler h;

    function setUp() public {
        esc = new JobEscrow(address(0xA11CE));
        h = new Handler(esc, address(0xA11CE));
        targetContract(address(h));
    }

    /// Escrowed ETH always equals the sum of funded-but-unsettled jobs.
    function invariant_balance_equals_locked() public view {
        assertEq(address(esc).balance, esc.totalLocked());
        assertEq(esc.totalLocked(), h.ghostFunded() - h.ghostPaidOut());
    }

    /// No job is ever settled (released or refunded) more than once.
    function invariant_settled_at_most_once() public view {
        uint256 n = h.idsLength();
        for (uint256 i = 0; i < n; i++) {
            assertLe(h.settleCount(h.ids(i)), 1);
        }
    }
}

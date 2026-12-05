// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";
import {JobEscrow} from "../src/JobEscrow.sol";

contract JobEscrowTest is Test {
    JobEscrow esc;
    address settler = address(0xA11CE);
    address requester = address(0xB0B);
    address provider = address(0xCAFE);
    bytes32 constant H = keccak256("result");

    function setUp() public {
        esc = new JobEscrow(settler);
        vm.deal(requester, 100 ether);
    }

    function _fund(bytes32 id) internal {
        vm.prank(requester);
        esc.fund{value: 1 ether}(id, provider, uint64(block.timestamp + 1 hours), H);
    }

    function test_release_once() public {
        _fund("j1");
        vm.prank(settler);
        esc.release("j1", H);
        assertEq(provider.balance, 1 ether);
        vm.prank(settler);
        vm.expectRevert(JobEscrow.NotFunded.selector);
        esc.release("j1", H);
        assertEq(provider.balance, 1 ether);
    }

    function test_release_requires_settler_and_hash() public {
        _fund("j2");
        vm.expectRevert(JobEscrow.NotSettler.selector);
        esc.release("j2", H);
        vm.prank(settler);
        vm.expectRevert(JobEscrow.HashMismatch.selector);
        esc.release("j2", keccak256("wrong"));
    }

    function test_refund_after_deadline_only_and_excludes_release() public {
        _fund("j3");
        vm.expectRevert(JobEscrow.DeadlineNotReached.selector);
        esc.refund("j3");
        vm.warp(block.timestamp + 2 hours);
        esc.refund("j3");
        assertEq(requester.balance, 100 ether);
        vm.prank(settler);
        vm.expectRevert(JobEscrow.NotFunded.selector);
        esc.release("j3", H);
    }

    function test_no_double_fund() public {
        _fund("j4");
        vm.prank(requester);
        vm.expectRevert(JobEscrow.JobExists.selector);
        esc.fund{value: 1 ether}("j4", provider, uint64(block.timestamp + 1 hours), H);
    }
}

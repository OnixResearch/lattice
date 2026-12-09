# Typed operator profiles for the bounded Linux workflow exchange transports:
# the Unix-domain profile (v1) and the guest vsock profile (vsock v1).

let MaximumFrameBytes = 33554432 in
let MaximumLogBytes = 16777216 in
let MaximumConnections = 65536 in
let MaximumDeadlineMilliseconds = 300000 in
let MaximumAllowedUsers = 64 in
let MaximumUserId = 4294967295 in
let MaximumAllowedCids = 64 in
# VMADDR_CID_ANY and VMADDR_PORT_ANY are never admissible.
let VsockAny = 4294967295 in

let PositiveAtMost = fun maximum => std.contract.from_predicate (fun value =>
  std.is_number value && value > 0 && value <= maximum
) in

let ExactSchema = std.contract.from_predicate (fun value =>
  value == "lattice.workflow-transport-profile.v1"
) in

let NonEmptySortedIds = fun max_count max_inclusive => std.contract.from_predicate (fun value =>
  if !std.is_array value then false else
  let state = std.array.fold_left
    (fun state item => {
      valid = state.valid
        && std.is_number item
        && item >= 0
        && item <= max_inclusive
        && (state.previous == null || state.previous < item),
      previous = item,
    })
    { valid = true, previous = null }
    value in
  std.array.length value > 0
  && std.array.length value <= max_count
  && state.valid
) in

let NonEmptyUsers = NonEmptySortedIds MaximumAllowedUsers MaximumUserId in

let TransportNonClaims = [
  "transport admission does not prove workflow correctness",
  "transport peer identity does not prove peer intent",
  "transport acceptance does not prove an operation executed",
  "transport response does not prove an external effect succeeded",
  "transport checks do not establish production deployment",
] in

let RequiredNonClaims = std.contract.from_predicate (fun value =>
  value == TransportNonClaims
) in

let TransportLimits = {
  maximum_frame_bytes | PositiveAtMost MaximumFrameBytes,
  maximum_log_bytes | PositiveAtMost MaximumLogBytes,
  maximum_connections | PositiveAtMost MaximumConnections,
  read_deadline_milliseconds | PositiveAtMost MaximumDeadlineMilliseconds,
  write_deadline_milliseconds | PositiveAtMost MaximumDeadlineMilliseconds,
} in

let PeerPolicy = {
  allowed_user_ids | NonEmptyUsers,
} in

let VsockExactSchema = std.contract.from_predicate (fun value =>
  value == "lattice.workflow-vsock-transport-profile.v1"
) in

let VsockPort = std.contract.from_predicate (fun value =>
  std.is_number value && value > 0 && value < VsockAny
) in

let NonEmptyCids = NonEmptySortedIds MaximumAllowedCids (VsockAny - 1) in

let RequiredNonClaimsIncluded = std.contract.from_predicate (fun value =>
  std.is_array value
  && std.array.all
    (fun required => std.array.elem required value)
    TransportNonClaims
) in

let VsockPeerPolicy = {
  allowed_cids | NonEmptyCids,
} in

{
  TransportProfile = {
    schema | ExactSchema,
    limits | TransportLimits,
    peers | PeerPolicy,
    non_claims | RequiredNonClaims,
  },
  VsockTransportProfile = {
    schema | VsockExactSchema,
    port | VsockPort,
    limits | TransportLimits,
    peers | VsockPeerPolicy,
    non_claims | RequiredNonClaimsIncluded,
  },
}

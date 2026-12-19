#!/bin/sh
set -eu
archive=$1 root=$2 release=$3 jobs=$4
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xf "$archive" --strip-components=1 -C "$work"

patch --batch -p1 -d "$work" <<'EOF_XR829_PATCH'
diff --git a/Makefile b/Makefile
index bacfae9..edf51e9 100644
--- a/Makefile
+++ b/Makefile
@@ -20,6 +20,8 @@ xradio_wlan-y := \
 	p2p.o
 
 ccflags-y += -DCONFIG_XRADIO_USE_EXTENSIONS
+ccflags-y += -DSUPPORT_HT40
+ccflags-y += -DSUPPORT_DPLL_CHECK
 
 ccflags-y += -DMCAST_FWDING
 ccflags-y += -DXRADIO_SUSPEND_RESUME_FILTER_ENABLE
diff --git a/ap.c b/ap.c
index 30784e9..2a1b39f 100644
--- a/ap.c
+++ b/ap.c
@@ -308,6 +308,9 @@ static int xradio_set_btcoexinfo(struct xradio_vif *priv)
 {
 	struct wsm_override_internal_txrate arg;
 	int ret = 0;
+#ifdef SUPPORT_HT40
+	u8 rateIndex = 0;
+#endif
 
 	if (priv->mode == NL80211_IFTYPE_STATION) {
 		/* Plumb PSPOLL and NULL template */
@@ -324,27 +327,58 @@ static int xradio_set_btcoexinfo(struct xradio_vif *priv)
 		if (priv->bss_params.operationalRateSet & ~0xF) {
 			ap_printk(XRADIO_DBG_NIY, "STA has ERP rates\n");
 			/* G or BG mode */
+#ifdef SUPPORT_HT40
+			rateIndex = (__ffs(priv->bss_params.operationalRateSet & ~0xF));
+			arg.internalTxRateEntry =
+				xradio_get_rate_entry(priv->hw_priv, 0, 0, rateIndex);
+#else
 			arg.internalTxRate = (__ffs(
 			priv->bss_params.operationalRateSet & ~0xF));
+#endif
 		} else {
 			ap_printk(XRADIO_DBG_NIY, "STA has non ERP rates\n");
 			/* B only mode */
+#ifdef SUPPORT_HT40
+			rateIndex = (__ffs(priv->association_mode.basicRateSet));
+			arg.internalTxRateEntry =
+				xradio_get_rate_entry(priv->hw_priv, 0, 0, rateIndex);
+#else
 			arg.internalTxRate = (__ffs(
 			priv->association_mode.basicRateSet));
+#endif
 		}
+#ifdef SUPPORT_HT40
+		rateIndex = (__ffs(priv->association_mode.basicRateSet));
+		arg.nonErpInterTxRateEntry =
+			xradio_get_rate_entry(priv->hw_priv, 0, 0, rateIndex);
+#else
 		arg.nonErpInternalTxRate = (__ffs(
 			priv->association_mode.basicRateSet));
+#endif
 	} else {
 		/* P2P mode */
+#ifdef SUPPORT_HT40
+		rateIndex = (__ffs(priv->bss_params.operationalRateSet & ~0xF));
+		arg.internalTxRateEntry =
+			xradio_get_rate_entry(priv->hw_priv, 0, 0, rateIndex);
+		arg.nonErpInterTxRateEntry = arg.internalTxRateEntry;
+#else
 		arg.internalTxRate = (__ffs(
 			priv->bss_params.operationalRateSet & ~0xF));
 		arg.nonErpInternalTxRate = (__ffs(
 			priv->bss_params.operationalRateSet & ~0xF));
+#endif
 	}
 
+#ifdef SUPPORT_HT40
+	ap_printk(XRADIO_DBG_NIY, "BTCOEX_INFO MODE %d, internalTxRateEntry: 0x%04x, "
+	          "nonErpInterTxRateEntry: 0x%04x\n", priv->mode,
+	          arg.internalTxRateEntry, arg.nonErpInterTxRateEntry);
+#else
 	ap_printk(XRADIO_DBG_NIY, "BTCOEX_INFO" "MODE %d, internalTxRate : %x,"
 	          "nonErpInternalTxRate: %x\n", priv->mode, arg.internalTxRate,
 	          arg.nonErpInternalTxRate);
+#endif
 
 	ret = WARN_ON(wsm_write_mib(xrwl_vifpriv_to_hwpriv(priv),
 	               WSM_MIB_ID_OVERRIDE_INTERNAL_TX_RATE, 
@@ -469,6 +503,7 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 		ap_printk(XRADIO_DBG_NIY, "BSS_CHANGED_ASSOC.\n");
 		if (cfg->assoc) { /* TODO: ibss_joined */
 			struct ieee80211_sta *sta = NULL;
+			bool mfp = false;
 			if (info->dtim_period)
 				priv->join_dtim_period = info->dtim_period;
 			priv->beacon_int = info->beacon_int;
@@ -480,6 +515,7 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 			if (info->bssid)
 				sta = ieee80211_find_sta(vif, info->bssid);
 			if (sta) {
+				mfp = sta->mfp;
 				/* TODO:COMBO:Change this once
 				* mac80211 changes are available */
 				BUG_ON(!hw_priv->channel);
@@ -492,8 +528,9 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 				priv->bss_params.operationalRateSet =__cpu_to_le32(
 				  xradio_rate_mask_to_wsm(hw_priv, sta->supp_rates[hw_priv->channel->band]));
 #endif
-				/* TODO by Icenowy: I think this may lead to some problems. */
-//				hw_priv->ht_oper.channel_type   = info->channel_type;
+				/* Derive channel_type from current chandef */
+				hw_priv->ht_oper.channel_type =
+					cfg80211_get_chandef_type(&dev->conf.chandef);
 				hw_priv->ht_oper.operation_mode = info->ht_operation_mode;
 			} else {
 				memset(&hw_priv->ht_oper, 0, sizeof(hw_priv->ht_oper));
@@ -525,6 +562,16 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 			}
 
 			if (sta) {
+#ifdef SUPPORT_HT40
+				__le32 ht_prot = 0;
+
+				if (hw_priv->ht_oper.operation_mode & IEEE80211_HT_OP_MODE_NON_GF_STA_PRSNT)
+					ht_prot |= __cpu_to_le32(WSM_NON_GREENFIELD_STA);
+				ht_prot |= __cpu_to_le32(
+					(hw_priv->ht_oper.operation_mode & IEEE80211_HT_OP_MODE_PROTECTION) << 2);
+				WARN_ON(wsm_write_mib(hw_priv, WSM_MID_ID_SET_HT_PROTECTION,
+				                       &ht_prot, sizeof(ht_prot), priv->if_id));
+#else
 				__le32 val = 0;
 				if (hw_priv->ht_oper.operation_mode & IEEE80211_HT_OP_MODE_NON_GF_STA_PRSNT) {
 					ap_printk(XRADIO_DBG_NIY,"[STA] Non-GF STA present\n");
@@ -533,8 +580,71 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 				}
 				WARN_ON(wsm_write_mib(hw_priv, WSM_MID_ID_SET_HT_PROTECTION,
 				                       &val, sizeof(val), priv->if_id));
+#endif
 			}
 
+#ifdef SUPPORT_HT40
+			{
+				struct phy_mode_cfg PhyModeCfg = { 0 };
+				bool w40;
+
+				memset(&priv->association_mode, 0,
+				       sizeof(priv->association_mode));
+				if (hw_priv->join_phy_mode_valid) {
+					/*
+					 * XR829 firmware stalls the link if
+					 * association mode changes channel width
+					 * or primary channel from join time.
+					 */
+					PhyModeCfg = hw_priv->join_phy_mode;
+				} else {
+					enum nl80211_channel_type ch_type =
+						cfg80211_get_chandef_type(&dev->conf.chandef);
+
+					PhyModeCfg.BandCfg = (hw_priv->channel->band == NL80211_BAND_5GHZ) ?
+						WSM_PHY_BAND_5G : WSM_PHY_BAND_2_4G;
+					if (PhyModeCfg.BandCfg == WSM_PHY_BAND_5G)
+						PhyModeCfg.ModemFlags = (MODEM_F_A_OFDM | MODEM_F_N_OFDM);
+					else
+						PhyModeCfg.ModemFlags = (MODEM_F_B_DSSS | MODEM_F_A_OFDM | MODEM_F_N_OFDM);
+
+					if (ch_type == NL80211_CHAN_HT40MINUS) {
+						PhyModeCfg.ChWidthCfg = CHAN_WIDTH_40MHz;
+						PhyModeCfg.PriChCfg   = PRIMARY_CH_1ST;
+					} else if (ch_type == NL80211_CHAN_HT40PLUS) {
+						PhyModeCfg.ChWidthCfg = CHAN_WIDTH_40MHz;
+						PhyModeCfg.PriChCfg   = PRIMARY_CH_2ND;
+					} else {
+						PhyModeCfg.ChWidthCfg = CHAN_WIDTH_20MHz;
+						PhyModeCfg.PriChCfg   = PRIMARY_CH_1ST;
+					}
+				}
+
+				w40 = (PhyModeCfg.ChWidthCfg == CHAN_WIDTH_40MHz) &&
+				      (dev->conf.chandef.width == NL80211_CHAN_WIDTH_40);
+
+				if (!xradio_is_ht(&hw_priv->ht_oper)) {
+					PhyModeCfg.ModemFlags &= ~(MODEM_F_N_OFDM);
+					PhyModeCfg.SGI_Enable = false;
+					PhyModeCfg.GF_Enable  = false;
+				} else {
+					PhyModeCfg.SGI_Enable = !!(hw_priv->ht_oper.ht_cap.cap &
+						(w40 ? IEEE80211_HT_CAP_SGI_40 : IEEE80211_HT_CAP_SGI_20));
+					PhyModeCfg.GF_Enable  = !!xradio_ht_greenfield(&hw_priv->ht_oper);
+				}
+
+				PhyModeCfg.STBC_Enable = false;
+				PhyModeCfg.PreambleCfg = info->use_short_preamble ?
+					WSM_JOIN_PREAMBLE_SHORT : WSM_JOIN_PREAMBLE_LONG;
+				PhyModeCfg.Reserved = 0;
+
+				priv->association_mode.PhyModeCfg = PhyModeCfg;
+				priv->association_mode.flags =
+					WSM_ASSOCIATION_MODE_USE_PHY_MODE_CFG |
+					WSM_ASSOCIATION_MODE_USE_BASIC_RATE_SET |
+					WSM_ASSOCIATION_MODE_USE_MPDU_START_SPACING;
+			}
+#else
 			priv->association_mode.greenfieldMode = xradio_ht_greenfield(&hw_priv->ht_oper);
 			priv->association_mode.flags =
 			  WSM_ASSOCIATION_MODE_SNOOP_ASSOC_FRAMES |
@@ -545,6 +655,7 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 
 			priv->association_mode.preambleType =
 			  (info->use_short_preamble ? WSM_JOIN_PREAMBLE_SHORT : WSM_JOIN_PREAMBLE_LONG);
+#endif
 			priv->association_mode.basicRateSet = __cpu_to_le32(
 			  xradio_rate_mask_to_wsm(hw_priv,info->basic_rates));
 			priv->association_mode.mpduStartSpacing =
@@ -568,6 +679,15 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 
 			ap_printk(XRADIO_DBG_MSG, "[STA] DTIM %d, interval: %d\n",
 			          priv->join_dtim_period, priv->beacon_int);
+#ifdef SUPPORT_HT40
+			ap_printk(XRADIO_DBG_MSG, "[STA] Preamble: %d, " \
+			          "Greenfield: %d, Aid: %d, Rates: 0x%.8X, Basic: 0x%.8X\n",
+			          priv->association_mode.PhyModeCfg.PreambleCfg,
+			          priv->association_mode.PhyModeCfg.GF_Enable,
+			          priv->bss_params.aid,
+			          priv->bss_params.operationalRateSet,
+			          priv->association_mode.basicRateSet);
+#else
 			ap_printk(XRADIO_DBG_MSG, "[STA] Preamble: %d, " \
 			          "Greenfield: %d, Aid: %d, Rates: 0x%.8X, Basic: 0x%.8X\n",
 			          priv->association_mode.preambleType,
@@ -575,6 +695,7 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 			          priv->bss_params.aid,
 			          priv->bss_params.operationalRateSet,
 			          priv->association_mode.basicRateSet);
+#endif
 			WARN_ON(wsm_set_association_mode(hw_priv, &priv->association_mode, priv->if_id));
 			WARN_ON(wsm_keep_alive_period(hw_priv, XRADIO_KEEP_ALIVE_PERIOD /* sec */,
 			                               priv->if_id));
@@ -595,11 +716,27 @@ void xradio_bss_info_changed(struct ieee80211_hw *dev,
 #else
 			WARN_ON(wsm_set_beacon_wakeup_period(hw_priv, priv->join_dtim_period, 0, priv->if_id));
 #endif
+			{
+				struct wsm_protected_mgmt_policy mgmt_policy = { };
+
+				if (mfp) {
+					mgmt_policy.protectedMgmtEnable = 1;
+					mgmt_policy.unprotectedMgmtFramesAllowed = 1;
+					mgmt_policy.encryptionForAuthFrame = 1;
+				}
+				WARN_ON(wsm_set_protected_mgmt_policy(hw_priv, &mgmt_policy,
+								      priv->if_id));
+			}
+
 			if (priv->htcap) {
 				wsm_lock_tx(hw_priv);
-				/* Statically enabling block ack for TX/RX */
-				WARN_ON(wsm_set_block_ack_policy(hw_priv, hw_priv->ba_tid_mask,
-				                                  hw_priv->ba_tid_mask, priv->if_id));
+				/* Statically enabling block ack for TX/RX. The
+				 * firmware cannot set up a TX session on an
+				 * MFP link (the AP's ADDBA response is
+				 * protected), so do not let it try. */
+				WARN_ON(wsm_set_block_ack_policy(hw_priv,
+						mfp ? 0 : hw_priv->ba_tid_mask,
+						hw_priv->ba_tid_mask, priv->if_id));
 				wsm_unlock_tx(hw_priv);
 			}
 
@@ -911,6 +1048,13 @@ int xradio_ampdu_action(struct ieee80211_hw *hw, struct ieee80211_vif *vif,
 
 	switch (params->action) {
 	case IEEE80211_AMPDU_RX_START:
+		/*
+		 * On MFP links the AP's ADDBA request is protected and handled
+		 * by mac80211 rather than firmware; accepting here leaves the
+		 * firmware dropping all aggregated data. Decline it.
+		 */
+		ret = (params->sta && params->sta->mfp) ? -EOPNOTSUPP : 0;
+		break;
 	case IEEE80211_AMPDU_RX_STOP:
 		/* Just return OK to mac80211 */
 		ret = 0;
@@ -977,8 +1121,15 @@ static int xradio_upload_beacon(struct xradio_vif *priv)
 	u8 *erp_inf, *ies, *ht_oper;
 	u32 ies_len;
 
+#ifdef SUPPORT_HT40
+	frame.rate = ((RATE_MODEM_LEGACY << MODEMTYPE_SHIFT) |
+		      (RATE_BANDWIDTH_20M << BANDWIDTH_SHIFT));
+	if (priv->vif->p2p || hw_priv->channel->band == NL80211_BAND_5GHZ)
+		frame.rate |= (A_RATES_OFF << RATEINDEX_SHIFT);
+#else
 	if (priv->vif->p2p || hw_priv->channel->band == NL80211_BAND_5GHZ)
 		frame.rate = WSM_TRANSMIT_RATE_6;
+#endif
 
 #if (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 0, 0))
 	frame.skb = ieee80211_beacon_get(priv->hw, priv->vif, 0);
@@ -1080,8 +1231,15 @@ static int xradio_upload_proberesp(struct xradio_vif *priv)
 	u8 *ssid_ie;
 #endif
 
+#ifdef SUPPORT_HT40
+	frame.rate = ((RATE_MODEM_LEGACY << MODEMTYPE_SHIFT) |
+		      (RATE_BANDWIDTH_20M << BANDWIDTH_SHIFT));
+	if (priv->vif->p2p || hw_priv->channel->band == NL80211_BAND_5GHZ)
+		frame.rate |= (A_RATES_OFF << RATEINDEX_SHIFT);
+#else
 	if (priv->vif->p2p || hw_priv->channel->band == NL80211_BAND_5GHZ)
 		frame.rate = WSM_TRANSMIT_RATE_6;
+#endif
 
 	frame.skb = ieee80211_proberesp_get(priv->hw, priv->vif);
 	if (WARN_ON(!frame.skb))
@@ -1124,7 +1282,11 @@ static int xradio_upload_pspoll(struct xradio_vif *priv)
 	int ret = 0;
 	struct wsm_template_frame frame = {
 		.frame_type = WSM_FRAME_TYPE_PS_POLL,
+#ifdef SUPPORT_HT40
+		.rate = XRADIO_INVALID_RATE_ENTRY,
+#else
 		.rate = 0xFF,
+#endif
 	};
 
 	frame.skb = ieee80211_pspoll_get(priv->hw, priv->vif);
@@ -1140,7 +1302,11 @@ static int xradio_upload_null(struct xradio_vif *priv)
 	int ret = 0;
 	struct wsm_template_frame frame = {
 		.frame_type = WSM_FRAME_TYPE_NULL,
+#ifdef SUPPORT_HT40
+		.rate = XRADIO_INVALID_RATE_ENTRY,
+#else
 		.rate = 0xFF,
+#endif
 	};
 
 #if (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 1, 0))
@@ -1166,7 +1332,11 @@ static int xradio_upload_qosnull(struct xradio_vif *priv)
 	struct xradio_common *hw_priv =xrwl_vifpriv_to_hwpriv(priv);
 	struct wsm_template_frame frame = {
 		.frame_type = WSM_FRAME_TYPE_QOS_NULL,
+#ifdef SUPPORT_HT40
+		.rate = XRADIO_INVALID_RATE_ENTRY,
+#else
 		.rate = 0xFF,
+#endif
 	};
 	if (!hw_priv) 
 		ap_printk(XRADIO_DBG_ERROR,"%s: Cannot find xradio_common pointer!\n",__FUNCTION__);
@@ -1215,6 +1385,21 @@ static int xradio_start_ap(struct xradio_vif *priv)
 #endif
 	struct ieee80211_bss_conf *conf = &priv->vif->bss_conf;
 	struct xradio_common *hw_priv = xrwl_vifpriv_to_hwpriv(priv);
+#ifdef SUPPORT_HT40
+	struct ieee80211_supported_band *sband;
+	struct phy_mode_cfg PhyModeCfg = { 0 };
+	enum nl80211_channel_type ch_type =
+		cfg80211_get_chandef_type(&hw_priv->hw->conf.chandef);
+	struct wsm_start start = {
+		.mode = priv->vif->p2p ? WSM_START_MODE_P2P_GO : WSM_START_MODE_AP,
+		/* TODO:COMBO:Change once mac80211 support is available */
+		.channelNumber = hw_priv->channel->hw_value,
+		.beaconInterval = conf->beacon_int,
+		.DTIMPeriod = conf->dtim_period,
+		.probeDelay = 100,
+		.basicRateSet = xradio_rate_mask_to_wsm(hw_priv, conf->basic_rates),
+	};
+#else
 	struct wsm_start start = {
 		.mode = priv->vif->p2p ? WSM_START_MODE_P2P_GO : WSM_START_MODE_AP,
 		/* TODO:COMBO:Change once mac80211 support is available */
@@ -1228,6 +1413,7 @@ static int xradio_start_ap(struct xradio_vif *priv)
 		.probeDelay = 100,
 		.basicRateSet = xradio_rate_mask_to_wsm(hw_priv, conf->basic_rates),
 	};
+#endif
 
 #ifdef TES_P2P_000B_EXTEND_INACTIVITY_CNT
 	///w, TES_P2P_000B WorkAround:
@@ -1251,6 +1437,41 @@ static int xradio_start_ap(struct xradio_vif *priv)
 
 	ap_printk(XRADIO_DBG_TRC,"%s\n", __FUNCTION__);
 
+#ifdef SUPPORT_HT40
+	sband = priv->hw->wiphy->bands[hw_priv->channel->band];
+	PhyModeCfg.BandCfg = hw_priv->channel->band;
+	if (PhyModeCfg.BandCfg == NL80211_BAND_5GHZ)
+		PhyModeCfg.ModemFlags = (MODEM_F_A_OFDM | MODEM_F_N_OFDM);
+	else
+		PhyModeCfg.ModemFlags = (MODEM_F_B_DSSS | MODEM_F_A_OFDM | MODEM_F_N_OFDM);
+
+	if (ch_type == NL80211_CHAN_HT40MINUS) {
+		PhyModeCfg.ChWidthCfg = CHAN_WIDTH_40MHz;
+		PhyModeCfg.PriChCfg   = PRIMARY_CH_1ST;
+	} else if (ch_type == NL80211_CHAN_HT40PLUS) {
+		PhyModeCfg.ChWidthCfg = CHAN_WIDTH_40MHz;
+		PhyModeCfg.PriChCfg   = PRIMARY_CH_2ND;
+	} else {
+		PhyModeCfg.ChWidthCfg = CHAN_WIDTH_20MHz;
+		PhyModeCfg.PriChCfg   = PRIMARY_CH_1ST;
+	}
+
+	if (ch_type == NL80211_CHAN_NO_HT || !sband) {
+		PhyModeCfg.ModemFlags &= ~(MODEM_F_N_OFDM);
+		PhyModeCfg.SGI_Enable = false;
+		PhyModeCfg.GF_Enable  = false;
+	} else {
+		PhyModeCfg.GF_Enable  = !!(sband->ht_cap.cap & IEEE80211_HT_CAP_GRN_FLD);
+		PhyModeCfg.SGI_Enable = !!(sband->ht_cap.cap &
+			(IEEE80211_HT_CAP_SGI_20 | IEEE80211_HT_CAP_SGI_40));
+	}
+
+	PhyModeCfg.STBC_Enable = false;
+	PhyModeCfg.PreambleCfg = conf->use_short_preamble ?
+		WSM_JOIN_PREAMBLE_SHORT : WSM_JOIN_PREAMBLE_LONG;
+	start.PhyModeCfg = PhyModeCfg;
+#endif
+
 	if (priv->if_id)
 		start.mode |= WSM_FLAG_MAC_INSTANCE_1;
 	else
@@ -1294,11 +1515,19 @@ static int xradio_start_ap(struct xradio_vif *priv)
 
 	memset(&priv->link_id_db, 0, sizeof(priv->link_id_db));
 
+#ifdef SUPPORT_HT40
+	ap_printk(XRADIO_DBG_NIY, "[AP] ch: %d(%d), bcn: %d(%d),"
+	          "bss_rate: 0x%.8X, ssid: %.*s.\n",
+	          start.channelNumber, start.PhyModeCfg.BandCfg,
+	          start.beaconInterval, start.DTIMPeriod, 
+	          start.basicRateSet, start.ssidLength, start.ssid);
+#else
 	ap_printk(XRADIO_DBG_NIY, "[AP] ch: %d(%d), bcn: %d(%d),"
 	          "bss_rate: 0x%.8X, ssid: %.*s.\n",
 	          start.channelNumber,  start.band,
 	          start.beaconInterval, start.DTIMPeriod, 
 	          start.basicRateSet, start.ssidLength, start.ssid);
+#endif
 	ret = WARN_ON(wsm_start(hw_priv, &start, priv->if_id));
 
 	if (!ret && priv->vif->p2p) {
diff --git a/fwio.c b/fwio.c
index 91958dd..1813abc 100644
--- a/fwio.c
+++ b/fwio.c
@@ -13,6 +13,7 @@
 #include <linux/vmalloc.h>
 #include <linux/sched.h>
 #include <linux/firmware.h>
+#include <linux/mmc/sdio_func.h>
 
 #include "xradio.h"
 #include "fwio.h"
@@ -98,15 +99,18 @@ static int xradio_parse_sdd(struct xradio_common *hw_priv, u32 *dpll)
 	case XR819_HW_REV0:
 		sdd_path = XR819_SDD_FILE;
 		break;
+	case XR829_HW_REV0:
+		sdd_path = XR829_SDD_FILE;
+		break;
 	default:
-		dev_dbg(hw_priv->pdev, "unknown hardware version.\n");
+		dev_err(hw_priv->pdev, "unknown hardware version.\n");
 		return ret;
 	}
 
 	ret = request_firmware(&hw_priv->sdd, sdd_path, hw_priv->pdev);
 	if (unlikely(ret)) {
-		dev_dbg(hw_priv->pdev, "can't load sdd file %s.\n",
-				sdd_path);
+		dev_err(hw_priv->pdev, "can't load sdd file %s (%d).\n",
+				sdd_path, ret);
 		return ret;
 	}
 
@@ -183,6 +187,53 @@ static int xradio_parse_sdd(struct xradio_common *hw_priv, u32 *dpll)
 	return ret;
 }
 
+#ifdef SUPPORT_DPLL_CHECK
+static int xradio_update_dpllctrl(struct xradio_common *hw_priv, u32 dpll_update)
+{
+	int ret = 0;
+	u32 val32 = 0;
+	u32 dpll_read = 0;
+	int i = 0;
+
+	xradio_ahb_read_32(hw_priv, PWRCTRL_WLAN_START_CFG, &val32);
+	do {
+		ret = xradio_ahb_read_32(hw_priv, PWRCTRL_WLAN_COMMON_CFG, &val32);
+		if (ret < 0)
+			break;
+		if (val32 & PWRCTRL_COMMON_REG_DONE) {
+			xradio_ahb_read_32(hw_priv, PWRCTRL_WLAN_DPLL_CTRL, &dpll_read);
+			if (dpll_update == dpll_read) {
+				dev_info(hw_priv->pdev, "XR829 DPLL sync ok=0x%08x\n", dpll_read);
+				break;
+			}
+		}
+		if ((val32 & PWRCTRL_COMMON_REG_ARBT) &&
+		    !(val32 & PWRCTRL_COMMON_REG_BT)) {
+			xradio_ahb_read_32(hw_priv, PWRCTRL_WLAN_DPLL_CTRL, &dpll_read);
+			if (dpll_update != dpll_read) {
+				dev_info(hw_priv->pdev, "XR829 DPLL update 0x%08x -> 0x%08x\n",
+					 dpll_read, dpll_update);
+				xradio_ahb_write_32(hw_priv, PWRCTRL_WLAN_DPLL_CTRL,
+						    dpll_update | 0x1);
+				msleep(5);
+			}
+			xradio_ahb_write_32(hw_priv, PWRCTRL_WLAN_COMMON_CFG,
+					    PWRCTRL_COMMON_REG_DONE);
+			break;
+		} else if (i < 100) {
+			msleep(i);
+			++i;
+		} else {
+			dev_err(hw_priv->pdev, "XR829 DPLL access timeout=0x%08x\n", val32);
+			ret = -ETIMEDOUT;
+			break;
+		}
+	} while (!ret);
+	xradio_ahb_write_32(hw_priv, PWRCTRL_WLAN_START_CFG, 0);
+	return ret;
+}
+#endif
+
 static int xradio_firmware(struct xradio_common *hw_priv)
 {
 	int ret, block, num_blocks;
@@ -197,8 +248,11 @@ static int xradio_firmware(struct xradio_common *hw_priv)
 	case XR819_HW_REV0:
 		fw_path = XR819_FIRMWARE;
 		break;
+	case XR829_HW_REV0:
+		fw_path = XR829_FIRMWARE;
+		break;
 	default:
-		dev_dbg(hw_priv->pdev, "invalid silicon revision %d.\n",
+		dev_err(hw_priv->pdev, "invalid silicon revision %d.\n",
 				hw_priv->hw_revision);
 		return -EINVAL;
 	}
@@ -312,12 +366,12 @@ static int xradio_firmware(struct xradio_common *hw_priv)
 		mdelay(i);
 	}
 	if (val32 != DOWNLOAD_SUCCESS) {
-		dev_dbg(hw_priv->pdev, "wait for download completion failed. " \
+		dev_err(hw_priv->pdev, "wait for download completion failed. " \
 		           "Read: 0x%.8X\n", val32);
 		ret = -ETIMEDOUT;
 		goto error;
 	} else {
-		dev_dbg(hw_priv->pdev, "Firmware completed.\n");
+		dev_info(hw_priv->pdev, "Firmware completed.\n");
 		ret = 0;
 	}
 
@@ -332,7 +386,8 @@ error:
 
 static int xradio_bootloader(struct xradio_common *hw_priv)
 {
-	const char *bl_path = XR819_BOOTLOADER;
+	const char *bl_path = (hw_priv->hw_revision == XR829_HW_REV0) ?
+			      XR829_BOOTLOADER : XR819_BOOTLOADER;
 	u32  addr = AHB_MEMORY_ADDRESS;
 	int ret;
 	u32 i;
@@ -342,8 +397,8 @@ static int xradio_bootloader(struct xradio_common *hw_priv)
 	/* Load a bootloader file */
 	ret = request_firmware(&bootloader, bl_path, hw_priv->pdev);
 	if (ret) {
-		dev_dbg(hw_priv->pdev, "can't load bootloader file %s.\n",
-				bl_path);
+		dev_err(hw_priv->pdev, "can't load bootloader file %s (%d).\n",
+				bl_path, ret);
 		goto error;
 	}
 
@@ -353,7 +408,7 @@ static int xradio_bootloader(struct xradio_common *hw_priv)
 		REG_WRITE(HIF_SRAM_BASE_ADDR_REG_ID, addr);
 		REG_WRITE(HIF_AHB_DPORT_REG_ID,data[i]);
 	}
-	dev_dbg(hw_priv->pdev, "Bootloader complete\n");
+	dev_info(hw_priv->pdev, "Bootloader complete\n");
 
 error:
 	if(bootloader) {
@@ -392,10 +447,15 @@ int xradio_load_firmware(struct xradio_common *hw_priv)
 		return -ENOTSUPP;
 	}
 	if (major_revision == 4) {
-		hw_priv->hw_revision = XR819_HW_REV0;
-		dev_dbg(hw_priv->pdev, "XRADIO_HW_REV 1.0 detected.\n");
+		if (hw_priv->sdio_func && hw_priv->sdio_func->device == 0x2282) {
+			hw_priv->hw_revision = XR829_HW_REV0;
+			dev_info(hw_priv->pdev, "XR829_HW_REV 1.0 detected.\n");
+		} else {
+			hw_priv->hw_revision = XR819_HW_REV0;
+			dev_info(hw_priv->pdev, "XR819_HW_REV 1.0 detected.\n");
+		}
 	} else {
-		dev_dbg(hw_priv->pdev, "Unsupported major revision %d.\n",
+		dev_err(hw_priv->pdev, "Unsupported major revision %d.\n",
 				major_revision);
 		return -ENOTSUPP;
 	}
@@ -463,21 +523,33 @@ int xradio_load_firmware(struct xradio_common *hw_priv)
 	/* Checking for access mode and download firmware. */
 	ret = xradio_reg_read_32(hw_priv, HIF_CONFIG_REG_ID, &val32);
 	if (ret < 0) {
-		dev_dbg(hw_priv->pdev, "check_access_mode: "
+		dev_err(hw_priv->pdev, "check_access_mode: "
 		           "can't read config register.\n");
 		goto out;
 	}
+	if (hw_priv->hw_revision == XR829_HW_REV0) {
+		val32 |= HIF_CONFIG_ACCESS_MODE_BIT;
+		ret = xradio_reg_write_32(hw_priv, HIF_CONFIG_REG_ID, val32);
+		if (ret < 0) {
+			dev_err(hw_priv->pdev, "check_access_mode: "
+			           "can't set access mode.\n");
+			goto out;
+		}
+#ifdef SUPPORT_DPLL_CHECK
+		xradio_update_dpllctrl(hw_priv, xradio_dllctrl_convert(dpll));
+#endif
+	}
 	if (val32 & HIF_CONFIG_ACCESS_MODE_BIT) {
 		/* Down bootloader. */
 		ret = xradio_bootloader(hw_priv);
 		if (ret < 0) {
-			dev_dbg(hw_priv->pdev, "can't download bootloader.\n");
+			dev_err(hw_priv->pdev, "can't download bootloader (%d).\n", ret);
 			goto out;
 		}
 		/* Down firmware. */
 		ret = xradio_firmware(hw_priv);
 		if (ret < 0) {
-			dev_dbg(hw_priv->pdev, "can't download firmware.\n");
+			dev_err(hw_priv->pdev, "can't download firmware (%d).\n", ret);
 			goto out;
 		}
 	} else {
@@ -486,6 +558,13 @@ int xradio_load_firmware(struct xradio_common *hw_priv)
 		/* TODO: verify this branch. Do we need something to do? */
 	}
 
+	/* Register Interrupt Handler after firmware load */
+	ret = sdio_irq_subscribe(hw_priv);
+	if (ret < 0) {
+		dev_err(hw_priv->pdev, "can't subscribe IRQ (%d).\n", ret);
+		goto out;
+	}
+
 	if (HIF_HW_TYPE_XRADIO  == hw_priv->hw_type) {
 		/* If device is XRADIO the IRQ enable/disable bits
 		 * are in CONFIG register */
@@ -542,6 +621,7 @@ int xradio_load_firmware(struct xradio_common *hw_priv)
 	return 0;
 
 unsubscribe:
+	sdio_irq_unsubscribe(hw_priv);
 out:
 	if (hw_priv->sdd) {
 		release_firmware(hw_priv->sdd);
@@ -552,6 +632,7 @@ out:
 
 int xradio_dev_deinit(struct xradio_common *hw_priv)
 {
+	sdio_irq_unsubscribe(hw_priv);
 	if (hw_priv->sdd) {
 		release_firmware(hw_priv->sdd);
 		hw_priv->sdd = NULL;
diff --git a/fwio.h b/fwio.h
index b5efeb1..d24c12e 100644
--- a/fwio.h
+++ b/fwio.h
@@ -16,6 +16,11 @@
 #define XR819_FIRMWARE      ("xr819/fw_xr819.bin")
 #define XR819_SDD_FILE      ("xr819/sdd_xr819.bin")
 
+#define XR829_HW_REV0       (8290)
+#define XR829_BOOTLOADER    ("xr829/boot_xr829.bin")
+#define XR829_FIRMWARE      ("xr829/fw_xr829.bin")
+#define XR829_SDD_FILE      ("xr829/sdd_xr829.bin")
+
 #define SDD_PTA_CFG_ELT_ID             0xEB
 #define SDD_REFERENCE_FREQUENCY_ELT_ID 0xC5
 #define FIELD_OFFSET(type, field) ((u8 *)&((type *)0)->field - (u8 *)0)
diff --git a/ht.c b/ht.c
index a9b3630..506b156 100644
--- a/ht.c
+++ b/ht.c
@@ -3,18 +3,31 @@
 #include "xradio.h"
 #include "sta.h"
 
+#ifndef SUPPORT_HT40
 #define AG_RATE_INDEX  6     //11a/g rate for important short frames in 5G.
+#endif
 
 #ifdef AP_HT_COMPAT_FIX
 #define AP_COMPAT_THRESHOLD  2000
 #define AP_COMPAT_MIN_CNT    200
 u8 ap_compat_bssid[ETH_ALEN] = {0};
+#ifdef SUPPORT_HT40
+int xradio_apcompat_detect(struct xradio_vif *priv, u16 rxedRateEntry)
+{
+	if ((GET_RATE_ENTRY_MODEM(rxedRateEntry) == FW_RATE_MODEM_LEGACY) &&
+	    (GET_RATE_ENTRY_RATEINDEX(rxedRateEntry) < 6)) {
+		priv->ht_compat_cnt++;
+		txrx_printk(XRADIO_DBG_MSG, "%s:rate=%d.\n", __func__,
+			    GET_RATE_ENTRY_RATEINDEX(rxedRateEntry));
+	} else {
+#else
 int xradio_apcompat_detect(struct xradio_vif *priv, u8 rx_rate)
 {
 	if (rx_rate < AG_RATE_INDEX) {
 		priv->ht_compat_cnt++;
 		txrx_printk(XRADIO_DBG_MSG,"%s:rate=%d.\n", __func__, rx_rate);
 	} else {
+#endif
 		priv->ht_compat_det |= 1;
 		priv->ht_compat_cnt = 0;
 		txrx_printk(XRADIO_DBG_NIY,"%s:HT compat detect\n", __func__);
diff --git a/ht.h b/ht.h
index 346b425..793a3e8 100644
--- a/ht.h
+++ b/ht.h
@@ -21,9 +21,24 @@ struct xradio_ht_oper {
 
 static inline int xradio_is_ht(const struct xradio_ht_oper *ht_oper)
 {
-	return ht_oper->channel_type != NL80211_CHAN_NO_HT;
+	return ht_oper->ht_cap.ht_supported;
 }
 
+#ifdef SUPPORT_HT40
+static inline int xradio_is_2040BSS(const struct xradio_ht_oper *ht_oper)
+{
+	return xradio_is_ht(ht_oper) &&
+	       (ht_oper->ht_cap.cap & IEEE80211_HT_CAP_SUP_WIDTH_20_40);
+}
+
+static inline int xradio_ht_ShortGI(const struct xradio_ht_oper *ht_oper)
+{
+	return xradio_is_ht(ht_oper) &&
+	       (ht_oper->ht_cap.cap &
+		(IEEE80211_HT_CAP_SGI_20 | IEEE80211_HT_CAP_SGI_40));
+}
+#endif
+
 static inline int xradio_ht_greenfield(const struct xradio_ht_oper *ht_oper)
 {
 	return (xradio_is_ht(ht_oper) &&
@@ -38,7 +53,11 @@ static inline int xradio_ht_ampdu_density(const struct xradio_ht_oper *ht_oper)
 	return ht_oper->ht_cap.ampdu_density;
 }
 
+#ifdef SUPPORT_HT40
+int xradio_apcompat_detect(struct xradio_vif *priv, u16 rxedRateEntry);
+#else
 int xradio_apcompat_detect(struct xradio_vif *priv, u8 rx_rate);
+#endif
 void xradio_remove_ht_ie(struct xradio_vif *priv, struct sk_buff *skb);
 
 #endif /* XRADIO_HT_H_INCLUDED */
diff --git a/hwio.c b/hwio.c
index b813333..429eca5 100644
--- a/hwio.c
+++ b/hwio.c
@@ -75,7 +75,7 @@ static int __xradio_write(struct xradio_common *hw_priv, u16 addr,
 static inline int __xradio_read_reg32(struct xradio_common *hw_priv,
                                        u16 addr, u32 *val)
 {
-	return __xradio_read(hw_priv, addr, val, sizeof(val), 0);
+	return __xradio_read(hw_priv, addr, val, sizeof(*val), 0);
 }
 
 static inline int __xradio_write_reg32(struct xradio_common *hw_priv,
diff --git a/hwio.h b/hwio.h
index 531c2b8..2e6853f 100644
--- a/hwio.h
+++ b/hwio.h
@@ -91,6 +91,14 @@ struct download_cntl_t {
 #define PAC_SHARED_MEMORY_SILICON  (PAC_BASE_ADDRESS_SILICON)
 #define APB_ADDR(addr)             (PAC_SHARED_MEMORY_SILICON + (addr))
 
+#define PWRCTRL_WLAN_ADDRESS       (SYS_BASE_ADDR_SILICON + 0x0AC80000)
+#define PWRCTRL_WLAN_START_CFG     (PWRCTRL_WLAN_ADDRESS + 0x18)
+#define PWRCTRL_WLAN_COMMON_CFG    (PWRCTRL_WLAN_ADDRESS + 0x178)
+#define PWRCTRL_COMMON_REG_DONE    (0x1)
+#define PWRCTRL_COMMON_REG_BT      (0x4)
+#define PWRCTRL_COMMON_REG_ARBT    (0x8)
+#define PWRCTRL_WLAN_DPLL_CTRL     (PWRCTRL_WLAN_ADDRESS + 0x154)
+
 /* ***************************************************************
 *Device register definitions
 *************************************************************** */
@@ -179,7 +187,7 @@ static inline int xradio_reg_write_16(struct xradio_common *hw_priv,
 static inline int xradio_reg_read_32(struct xradio_common *hw_priv,
                                       u16 addr, u32 *val)
 {
-	return xradio_reg_read(hw_priv, addr, val, sizeof(val));
+	return xradio_reg_read(hw_priv, addr, val, sizeof(*val));
 }
 
 static inline int xradio_reg_write_32(struct xradio_common *hw_priv,
@@ -205,7 +213,7 @@ static inline int xradio_ahb_read(struct xradio_common *hw_priv, u32 addr,
 static inline int xradio_apb_read_32(struct xradio_common *hw_priv,
                                       u32 addr, u32 *val)
 {
-	return xradio_apb_read(hw_priv, addr, val, sizeof(val));
+	return xradio_apb_read(hw_priv, addr, val, sizeof(*val));
 }
 
 static inline int xradio_apb_write_32(struct xradio_common *hw_priv,
@@ -217,7 +225,7 @@ static inline int xradio_apb_write_32(struct xradio_common *hw_priv,
 static inline int xradio_ahb_read_32(struct xradio_common *hw_priv,
                                       u32 addr, u32 *val)
 {
-	return xradio_ahb_read(hw_priv, addr, val, sizeof(val));
+	return xradio_ahb_read(hw_priv, addr, val, sizeof(*val));
 }
 
 static inline int xradio_ahb_write_32(struct xradio_common *hw_priv,
@@ -226,4 +234,13 @@ static inline int xradio_ahb_write_32(struct xradio_common *hw_priv,
 	return xradio_ahb_write(hw_priv, addr, &val, sizeof(val));
 }
 
+static inline u32 xradio_dllctrl_convert(u32 dpll)
+{
+	return ((((dpll >> 31) & 0x1) << 0) |
+		(((dpll >> 29) & 0x3) << 1) |
+		(((dpll >> 12) & 0x1) << 3) |
+		(((dpll >> 13) & 0xffff) << 4) |
+		(((dpll >> 4) & 0xff) << 20));
+}
+
 #endif /* XRADIO_HWIO_H_INCLUDED */
diff --git a/main.c b/main.c
index dd64ec1..e2a4561 100644
--- a/main.c
+++ b/main.c
@@ -11,6 +11,7 @@
 
 #include <linux/firmware.h>
 #include <net/cfg80211.h>
+#include <linux/nvmem-consumer.h>
 #include <linux/of_net.h>
 #include <linux/mmc/sdio_func.h>
 #include <linux/version.h>
@@ -110,13 +111,22 @@ static struct ieee80211_supported_band xradio_band_2ghz = {
 	.n_bitrates = xradio_g_rates_size,
 	.ht_cap = {
 		.cap = IEEE80211_HT_CAP_GRN_FLD |
+#ifdef SUPPORT_HT40
+		       IEEE80211_HT_CAP_SUP_WIDTH_20_40 |
+		       IEEE80211_HT_CAP_SGI_20 |
+		       IEEE80211_HT_CAP_SGI_40 |
+#endif
 		       (1 << IEEE80211_HT_CAP_RX_STBC_SHIFT),
 		.ht_supported  = 1,
 		.ampdu_factor  = IEEE80211_HT_MAX_AMPDU_32K,
 		.ampdu_density = IEEE80211_HT_MPDU_DENSITY_NONE,
 		.mcs = {
 			.rx_mask[0] = 0xFF,
+#ifdef SUPPORT_HT40
+			.rx_highest = __cpu_to_le16(0x0),
+#else
 			.rx_highest = __cpu_to_le16(0x41),
+#endif
 			.tx_params  = IEEE80211_HT_MCS_TX_DEFINED,
 		},
 	},
@@ -481,10 +491,10 @@ int xradio_register_common(struct ieee80211_hw *dev)
 	SET_IEEE80211_DEV(dev, hw_priv->pdev);
 	err = ieee80211_register_hw(dev);
 	if (err) {
-		dev_dbg(hw_priv->pdev, "Cannot register device (%d).\n", err);
+		dev_err(hw_priv->pdev, "Cannot register device (%d).\n", err);
 		return err;
 	}
-	dev_dbg(hw_priv->pdev, "is registered as '%s'\n",
+	dev_info(hw_priv->pdev, "is registered as '%s'\n",
 	           wiphy_name(dev->wiphy));
 
 	hw_priv->driver_ready = 1;
@@ -532,6 +542,27 @@ int xradio_core_init(struct sdio_func* func)
 	// fill in mac addresses
 	if (hw_priv->pdev->of_node) {
 		err = of_get_mac_address(hw_priv->pdev->of_node, addr);
+		if (err < 0) {
+			struct nvmem_cell *cell = of_nvmem_cell_get(hw_priv->pdev->of_node, "sid");
+			if (!IS_ERR(cell)) {
+				size_t len = 0;
+				u8 *sid = nvmem_cell_read(cell, &len);
+				nvmem_cell_put(cell);
+				if (!IS_ERR(sid)) {
+					if (len >= 16) {
+						addr[0] = 0x02;
+						addr[1] = sid[0];
+						addr[2] = sid[15];
+						addr[3] = sid[14];
+						addr[4] = sid[13];
+						addr[5] = sid[12];
+						err = 0;
+						dev_info(hw_priv->pdev, "derived mac address %pM from sid\n", addr);
+					}
+					kfree(sid);
+				}
+			}
+		}
 	}
 	if (err < 0) {
 		dev_warn(hw_priv->pdev, "no mac address provided, using random\n");
@@ -586,11 +617,11 @@ int xradio_core_init(struct sdio_func* func)
 
 		/* TODO: Needs to find how to reset device */
 		/*       in QUEUE mode properly.           */
-		dev_dbg(hw_priv->pdev, "Firmware Startup Timeout!\n");
+		dev_err(hw_priv->pdev, "Firmware Startup Timeout!\n");
 		err = -ETIMEDOUT;
 		goto err4;
 	}
-	dev_dbg(hw_priv->pdev, "Firmware Startup Done.\n");
+	dev_info(hw_priv->pdev, "Firmware Startup Done.\n");
 
 	/* Keep device wake up. */
 	WARN_ON(xradio_reg_write_16(hw_priv, HIF_CONTROL_REG_ID, HIF_CTRL_WUP_BIT));
diff --git a/rx.c b/rx.c
index 9528245..dee59bd 100644
--- a/rx.c
+++ b/rx.c
@@ -118,7 +118,7 @@ void xradio_rx_cb(struct xradio_vif *priv,
 	if(ieee80211_is_deauth(frame->frame_control))
 		dev_dbg(hw_priv->pdev, "vif %d: deauth\n", priv->if_id);
 
-	hdr->flag = 0;
+	memset(hdr, 0, sizeof(*hdr));
 
 	if (unlikely(priv->mode == NL80211_IFTYPE_UNSPECIFIED)) {
 		/* STA is stopped. */
@@ -210,11 +210,32 @@ void xradio_rx_cb(struct xradio_vif *priv,
 #ifdef AP_HT_COMPAT_FIX
 	if (!priv->ht_compat_det && priv->htcap &&
 		ieee80211_is_data_qos(frame->frame_control)) {
+#ifdef SUPPORT_HT40
+		if(xradio_apcompat_detect(priv, arg->rxedRateEntry))
+			goto drop;
+#else
 		if(xradio_apcompat_detect(priv, arg->rxedRate))
 			goto drop;
+#endif
 	}
 #endif
        
+#ifdef SUPPORT_HT40
+	if (GET_RATE_ENTRY_MODEM(arg->rxedRateEntry) == FW_RATE_MODEM_HTOFDM) {
+		hdr->encoding = RX_ENC_HT;
+		hdr->rate_idx = GET_RATE_ENTRY_RATEINDEX(arg->rxedRateEntry);
+		if (GET_RATE_ENTRY_BANDWIDTH(arg->rxedRateEntry) == FW_RATE_BW_40M)
+			hdr->bw = RATE_INFO_BW_40;
+		if (GET_RATE_ENTRY_FLAGS(arg->rxedRateEntry) & FW_RATE_F_SGI)
+			hdr->enc_flags |= RX_ENC_FLAG_SHORT_GI;
+	} else {
+		u8 ridx = GET_RATE_ENTRY_RATEINDEX(arg->rxedRateEntry);
+		u8 bidx = (hdr->band == NL80211_BAND_5GHZ) ? 1 : 0;
+		hdr->rate_idx = (ridx < 14) ? LegacyRxedRateLut[bidx][ridx] : 0;
+		if (GET_RATE_ENTRY_FLAGS(arg->rxedRateEntry) & FW_RATE_F_SPRE)
+			hdr->enc_flags |= RX_ENC_FLAG_SHORTPRE;
+	}
+#else
 	if (arg->rxedRate >= 14) {
 		hdr->encoding = RX_ENC_HT;
 		hdr->rate_idx = arg->rxedRate - 14;
@@ -226,6 +247,7 @@ void xradio_rx_cb(struct xradio_vif *priv,
 	} else {
 		hdr->rate_idx = arg->rxedRate;
 	}
+#endif
 
 	hdr->signal = (s8)arg->rcpiRssi;
 	hdr->antenna = 0;
diff --git a/scan.c b/scan.c
index e9e22ea..5bd71b6 100644
--- a/scan.c
+++ b/scan.c
@@ -349,7 +349,9 @@ void xradio_scan_work(struct work_struct *work)
 	struct xradio_vif *priv;
 	struct ieee80211_channel **it;
 	struct wsm_scan scan = {
+#ifndef SUPPORT_HT40
 		.scanType = WSM_SCAN_TYPE_FOREGROUND,
+#endif
 		.scanFlags = 0, /* TODO:COMBO */
 		//.scanFlags = WSM_SCAN_FLAG_SPLIT_METHOD, /* TODO:COMBO */
 	};
@@ -370,10 +372,18 @@ void xradio_scan_work(struct work_struct *work)
 		return;
 	}
 
+#ifdef SUPPORT_HT40
+	SET_SCAN_TYPE(&scan.scanFlags, WSM_SCAN_TYPE_FOREGROUND);
+	if (priv->if_id)
+		SET_SCAN_FLAG(&scan.scanFlags, WSM_FLAG_MAC_INSTANCE_1);
+	else
+		CLR_SCAN_FLAG(&scan.scanFlags, WSM_FLAG_MAC_INSTANCE_1);
+#else
 	if (priv->if_id)
 		scan.scanFlags |= WSM_FLAG_MAC_INSTANCE_1;
 	else
 		scan.scanFlags &= ~WSM_FLAG_MAC_INSTANCE_1;
+#endif
 
 	/* No need to set WSM_SCAN_FLAG_FORCE_BACKGROUND in BSS_LOSS work. 
 	 * yangfh 2015-11-11 18:45:02 */
@@ -460,10 +470,23 @@ void xradio_scan_work(struct work_struct *work)
 		}
 		scan.band = first->band;
 
+#ifdef SUPPORT_HT40
+		if (hw_priv->scan.req->no_cck)
+			scan.TransmitRateEntry =
+				((RATE_MODEM_LEGACY << MODEMTYPE_SHIFT) |
+				 (RATE_BANDWIDTH_20M << BANDWIDTH_SHIFT) |
+				 (WSM_TRANSMIT_RATE_6 << 4));
+		else
+			scan.TransmitRateEntry =
+				((RATE_MODEM_LEGACY << MODEMTYPE_SHIFT) |
+				 (RATE_BANDWIDTH_20M << BANDWIDTH_SHIFT) |
+				 (WSM_TRANSMIT_RATE_1 << 4));
+#else
 		if (hw_priv->scan.req->no_cck)
 			scan.maxTransmitRate = WSM_TRANSMIT_RATE_6;
 		else
 			scan.maxTransmitRate = WSM_TRANSMIT_RATE_1;
+#endif
 
 		/* TODO: Is it optimal? */
 		scan.numOfProbeRequests = passiveScan ? 0 : 2;
@@ -477,8 +500,13 @@ void xradio_scan_work(struct work_struct *work)
 		 * FW team says that driver may not use FG scan
 		 * when joined. */
 		if (priv->join_status == XRADIO_JOIN_STATUS_STA) {
+#ifdef SUPPORT_HT40
+			SET_SCAN_TYPE(&scan.scanFlags, WSM_SCAN_TYPE_BACKGROUND);
+			SET_SCAN_FLAG(&scan.scanFlags, WSM_SCAN_FLAG_FORCE_BACKGROUND);
+#else
 			scan.scanType = WSM_SCAN_TYPE_BACKGROUND;
 			scan.scanFlags = WSM_SCAN_FLAG_FORCE_BACKGROUND;
+#endif
 		}
 		scan.ch = kzalloc(sizeof(struct wsm_scan_ch) *
 				  (it - hw_priv->scan.curr), GFP_KERNEL);
@@ -779,7 +807,11 @@ void xradio_probe_work(struct work_struct *work)
 		.maxChannelTime = 10,
 	} };
 	struct wsm_scan scan = {
+#ifdef SUPPORT_HT40
+		.scanFlags = 0,
+#else
 		.scanType = WSM_SCAN_TYPE_FOREGROUND,
+#endif
 		.numOfProbeRequests = 1,
 		.probeDelay = 0,
 		.numOfChannels = 1,
@@ -819,9 +851,24 @@ void xradio_probe_work(struct work_struct *work)
 		return;
 	}
 	wsm = (struct wsm_tx *)frame.skb->data;
+#ifdef SUPPORT_HT40
+	scan.TransmitRateEntry = __le16_to_cpu(wsm->TxRateEntry);
+#else
 	scan.maxTransmitRate = wsm->maxTxRate;
+#endif
 	scan.band = (hw_priv->channel->band == NL80211_BAND_5GHZ) ?
 	             WSM_PHY_BAND_5G : WSM_PHY_BAND_2_4G;
+#ifdef SUPPORT_HT40
+	SET_SCAN_TYPE(&scan.scanFlags, WSM_SCAN_TYPE_FOREGROUND);
+	if (priv->join_status == XRADIO_JOIN_STATUS_STA) {
+		SET_SCAN_TYPE(&scan.scanFlags, WSM_SCAN_TYPE_BACKGROUND);
+		SET_SCAN_FLAG(&scan.scanFlags, WSM_SCAN_FLAG_FORCE_BACKGROUND);
+		if (priv->if_id)
+			SET_SCAN_FLAG(&scan.scanFlags, WSM_FLAG_MAC_INSTANCE_1);
+		else
+			CLR_SCAN_FLAG(&scan.scanFlags, WSM_FLAG_MAC_INSTANCE_1);
+	}
+#else
 	if (priv->join_status == XRADIO_JOIN_STATUS_STA) {
 		scan.scanType  = WSM_SCAN_TYPE_BACKGROUND;
 		scan.scanFlags = WSM_SCAN_FLAG_FORCE_BACKGROUND;
@@ -830,6 +877,7 @@ void xradio_probe_work(struct work_struct *work)
 		else
 			scan.scanFlags &= ~WSM_FLAG_MAC_INSTANCE_1;
 	}
+#endif
 
 	/* No need to set WSM_SCAN_FLAG_FORCE_BACKGROUND in BSS_LOSS work. 
 	 * yangfh 2015-11-11 18:45:02 */
diff --git a/sdio.c b/sdio.c
index cdc3ae0..47177ae 100644
--- a/sdio.c
+++ b/sdio.c
@@ -25,9 +25,11 @@
 /* sdio vendor id and device id*/
 #define SDIO_VENDOR_ID_XRADIO 0x0020
 #define SDIO_DEVICE_ID_XRADIO 0x2281
+#define SDIO_VENDOR_ID_XR829  0x0A9E
+#define SDIO_DEVICE_ID_XR829  0x2282
 static const struct sdio_device_id xradio_sdio_ids[] = {
 	{ SDIO_DEVICE(SDIO_VENDOR_ID_XRADIO, SDIO_DEVICE_ID_XRADIO) },
-	//{ SDIO_DEVICE(SDIO_ANY_ID, SDIO_ANY_ID) },
+	{ SDIO_DEVICE(SDIO_VENDOR_ID_XR829, SDIO_DEVICE_ID_XR829) },
 	{ /* end: all zeroes */			},
 };
 
@@ -136,65 +138,95 @@ int sdio_pm(struct xradio_common *self, bool  suspend)
 
 static const struct of_device_id xradio_sdio_of_match_table[] = {
 	{ .compatible = "xradio,xr819" },
+	{ .compatible = "xradio,xr829" },
 	{ }
 };
 
-static int xradio_probe_of(struct sdio_func *func)
+static void sdio_inband_irq_handler(struct sdio_func *func)
 {
+	struct xradio_common *self = sdio_get_drvdata(func);
+	if (self != NULL)
+		xradio_irq_handler(self);
+}
+
+static int xradio_oob_irq;
+
+int sdio_irq_subscribe(struct xradio_common *self)
+{
+	struct sdio_func *func = self->sdio_func;
 	struct device *dev = &func->dev;
 	struct device_node *np = dev->of_node;
-	const struct of_device_id *of_id;
-	int irq;
+	int irq = 0;
+	int ret;
 
-	of_id = of_match_node(xradio_sdio_of_match_table, np);
-	if (!of_id)
-		return -ENODEV;
+	if (np && of_match_node(xradio_sdio_of_match_table, np))
+		irq = irq_of_parse_and_map(np, 0);
+
+	if (irq > 0) {
+		dev_info(dev, "using OOB GPIO IRQ %d\n", irq);
+		ret = request_irq(irq, sdio_irq_handler, 0, "xradio", func);
+		if (ret) {
+			dev_err(dev, "request_irq(%d) failed (%d)\n", irq, ret);
+			return ret;
+		}
+		xradio_oob_irq = irq;
+		ret = sdio_enableint(func);
+		if (ret) {
+			free_irq(irq, func);
+			xradio_oob_irq = 0;
+		}
+		return ret;
+	}
 
-	//pdev_data->family = of_id->data;
+	dev_info(dev, "using in-band SDIO IRQ\n");
+	sdio_claim_host(func);
+	ret = sdio_claim_irq(func, sdio_inband_irq_handler);
+	sdio_release_host(func);
+	if (ret)
+		dev_err(dev, "sdio_claim_irq failed (%d)\n", ret);
+	return ret;
+}
 
-	irq = irq_of_parse_and_map(np, 0);
-	if (!irq) {
-		dev_err(dev, "No irq in platform data\n");
-		return -EINVAL;
+void sdio_irq_unsubscribe(struct xradio_common *self)
+{
+	struct sdio_func *func = self->sdio_func;
+
+	if (xradio_oob_irq > 0) {
+		free_irq(xradio_oob_irq, func);
+		xradio_oob_irq = 0;
+	} else if (func->irq_handler) {
+		sdio_claim_host(func);
+		sdio_release_irq(func);
+		sdio_release_host(func);
 	}
-
-	return devm_request_irq(dev, irq, sdio_irq_handler, 0, "xradio", func);
 }
 
 /* Probe Function to be called by SDIO stack when device is discovered */
 static int sdio_probe(struct sdio_func *func,
                       const struct sdio_device_id *id)
 {
-	dev_dbg(&func->dev, "XRadio Device:sdio clk=%d\n",
-	            func->card->host->ios.clock);
-	dev_dbg(&func->dev, "sdio func->class=%x\n", func->class);
-	dev_dbg(&func->dev, "sdio_vendor: 0x%04x\n", func->vendor);
-	dev_dbg(&func->dev, "sdio_device: 0x%04x\n", func->device);
-	dev_dbg(&func->dev, "Function#: 0x%04x\n",   func->num);
-
-#if 0  //for odly and sdly debug.
-{
-	u32 sdio_param = 0;
-	sdio_param = readl(__io_address(0x01c20088));
-	sdio_param &= ~(0xf<<8);
-	sdio_param |= 3<<8;
-	sdio_param &= ~(0xf<<20);
-	sdio_param |= s_dly<<20;
-	writel(sdio_param, __io_address(0x01c20088));
-	sbus_printk(XRADIO_DBG_ALWY, "%s: 0x01c20088=0x%08x\n", __func__, sdio_param);
-}
-#endif
+	int err;
 
-	xradio_probe_of(func);
+	dev_info(&func->dev, "XRadio SDIO %04x:%04x clk=%d\n",
+		 func->vendor, func->device, func->card->host->ios.clock);
 
 	func->card->quirks |= MMC_QUIRK_BROKEN_BYTE_MODE_512;
 	sdio_claim_host(func);
-	sdio_enable_func(func);
+	err = sdio_enable_func(func);
 	sdio_release_host(func);
+	if (err) {
+		dev_err(&func->dev, "sdio_enable_func failed (%d)\n", err);
+		return err;
+	}
 
-	sdio_enableint(func);
-
-	xradio_core_init(func);
+	err = xradio_core_init(func);
+	if (err) {
+		dev_err(&func->dev, "xradio_core_init failed (%d)\n", err);
+		sdio_claim_host(func);
+		sdio_disable_func(func);
+		sdio_release_host(func);
+		return err;
+	}
 
 	return 0;
 }
@@ -257,3 +289,6 @@ void xradio_sdio_unregister(){
 }
 
 MODULE_DEVICE_TABLE(sdio, xradio_sdio_ids);
+MODULE_FIRMWARE("xr829/boot_xr829.bin");
+MODULE_FIRMWARE("xr829/fw_xr829.bin");
+MODULE_FIRMWARE("xr829/sdd_xr829.bin");
diff --git a/sdio.h b/sdio.h
index ea3c45a..1f37cba 100644
--- a/sdio.h
+++ b/sdio.h
@@ -10,6 +10,8 @@ int sdio_data_read(struct xradio_common *self, unsigned int addr, void *dst,
 int sdio_data_write(struct xradio_common *self, unsigned int addr, const void *src,
 		int count);
 int sdio_pm(struct xradio_common *self, bool  suspend);
+int sdio_irq_subscribe(struct xradio_common *self);
+void sdio_irq_unsubscribe(struct xradio_common *self);
 
 int xradio_sdio_register(void);
 void xradio_sdio_unregister(void);
diff --git a/sta.c b/sta.c
index 8fa21e2..3011aad 100644
--- a/sta.c
+++ b/sta.c
@@ -467,7 +467,12 @@ void xradio_update_filtering(struct xradio_vif *priv)
 	};
 	static struct wsm_beacon_filter_control bf_auto = {
 		.enabled = WSM_BEACON_FILTER_ENABLE |
+#ifdef SUPPORT_HT40
+			WSM_BEACON_FILTER_AUTO_ERP |
+			WSM_BEACON_FILTER_AUTO_HT,
+#else
 			WSM_BEACON_FILTER_AUTO_ERP,
+#endif
 		.bcn_count = 1,
 	};
 
@@ -1424,6 +1429,39 @@ void xradio_join_work(struct work_struct *work)
 
 	mutex_lock(&hw_priv->conf_mutex);
 	{
+#ifdef SUPPORT_HT40
+		const struct cfg80211_chan_def *def = &hw_priv->hw->conf.chandef;
+		struct wsm_join join = {
+			.mode = (bss->capability & WLAN_CAPABILITY_IBSS) ?
+				WSM_JOIN_MODE_IBSS : WSM_JOIN_MODE_BSS,
+			.probeForJoin = 1,
+			/* dtimPeriod will be updated after association */
+			.dtimPeriod = 1,
+			.beaconInterval = bss->beacon_interval,
+		};
+
+		join.PhyModeCfg.BandCfg     = (hw_priv->channel->band == NL80211_BAND_5GHZ) ?
+			WSM_PHY_BAND_5G : WSM_PHY_BAND_2_4G;
+		join.PhyModeCfg.ModemFlags  = (hw_priv->channel->band ==
+			NL80211_BAND_5GHZ) ? (MODEM_F_A_OFDM | MODEM_F_N_OFDM) :
+				(MODEM_F_B_DSSS | MODEM_F_A_OFDM | MODEM_F_N_OFDM);
+		join.PhyModeCfg.PreambleCfg = PREAMBLE_L;
+		join.PhyModeCfg.ChWidthCfg  = CHAN_WIDTH_20MHz;
+		join.PhyModeCfg.PriChCfg    = PRIMARY_CH_1ST;
+		join.PhyModeCfg.SGI_Enable  = false;
+		join.PhyModeCfg.STBC_Enable = false;
+		join.PhyModeCfg.GF_Enable   = false;
+		join.PhyModeCfg.Reserved    = 0;
+
+		if (def->chan && def->width == NL80211_CHAN_WIDTH_40 &&
+		    def->chan == hw_priv->channel) {
+			join.PhyModeCfg.ChWidthCfg = CHAN_WIDTH_40MHz;
+			/* secondary above (HT40+) = 2ND, below (HT40-) = 1ST */
+			join.PhyModeCfg.PriChCfg =
+				(def->center_freq1 > def->chan->center_freq) ?
+				PRIMARY_CH_2ND : PRIMARY_CH_1ST;
+		}
+#else
 		struct wsm_join join = {
 			.mode = (bss->capability & WLAN_CAPABILITY_IBSS) ?
 				WSM_JOIN_MODE_IBSS : WSM_JOIN_MODE_BSS,
@@ -1434,6 +1472,7 @@ void xradio_join_work(struct work_struct *work)
 			.dtimPeriod = 1,
 			.beaconInterval = bss->beacon_interval,
 		};
+#endif
 
 		if (priv->if_id)
 			join.flags |= WSM_FLAG_MAC_INSTANCE_1;
@@ -1466,6 +1505,13 @@ void xradio_join_work(struct work_struct *work)
 
 		/* basicRateSet will be updated after association.
 		Currently these values are hardcoded */
+#ifdef SUPPORT_HT40
+		if (hw_priv->channel->band == NL80211_BAND_5GHZ) {
+			join.basicRateSet = 64; /*6 mbps*/
+		} else {
+			join.basicRateSet = 7; /*1, 2, 5.5 mbps*/
+		}
+#else
 		if (hw_priv->channel->band == NL80211_BAND_5GHZ) {
 			join.band = WSM_PHY_BAND_5G;
 			join.basicRateSet = 64; /*6 mbps*/
@@ -1473,6 +1519,7 @@ void xradio_join_work(struct work_struct *work)
 			join.band = WSM_PHY_BAND_2_4G;
 			join.basicRateSet = 7; /*1, 2, 5.5 mbps*/
 		}
+#endif
 		memcpy(&join.bssid[0], bssid, sizeof(join.bssid));
 		memcpy(&priv->join_bssid[0], bssid, sizeof(priv->join_bssid));
 
@@ -1493,6 +1540,9 @@ void xradio_join_work(struct work_struct *work)
 
 		if (priv->vif->p2p) {
 			join.flags |= WSM_JOIN_FLAGS_P2P_GO;
+#ifdef SUPPORT_HT40
+			join.PhyModeCfg.ModemFlags &= ~(MODEM_F_B_DSSS);
+#endif
 			join.basicRateSet =
 				xradio_rate_mask_to_wsm(hw_priv, 0xFF0);
 		}
@@ -1526,11 +1576,20 @@ void xradio_join_work(struct work_struct *work)
 		wsm_set_protected_mgmt_policy(hw_priv, &mgmt_policy, priv->if_id);
 
 		if (wsm_join(hw_priv, &join, priv->if_id)) {
+#ifdef SUPPORT_HT40
+			hw_priv->join_phy_mode_valid = false;
+			memset(&hw_priv->join_phy_mode, 0,
+			       sizeof(hw_priv->join_phy_mode));
+#endif
 			memset(&priv->join_bssid[0],
 				0, sizeof(priv->join_bssid));
 			xradio_queue_remove(queue, hw_priv->pending_frame_id);
 			cancel_delayed_work_sync(&priv->join_timeout);
 		} else {
+#ifdef SUPPORT_HT40
+			hw_priv->join_phy_mode = join.PhyModeCfg;
+			hw_priv->join_phy_mode_valid = true;
+#endif
 			/* Upload keys */
 			xradio_queue_requeue(queue, hw_priv->pending_frame_id,
 						true);
@@ -1624,6 +1683,11 @@ void xradio_unjoin_work(struct work_struct *work)
 		priv->disable_beacon_filter = false;
 		xradio_update_filtering(priv);
 		priv->setbssparams_done = false;
+#ifdef SUPPORT_HT40
+		hw_priv->join_phy_mode_valid = false;
+		memset(&hw_priv->join_phy_mode, 0,
+		       sizeof(hw_priv->join_phy_mode));
+#endif
 		memset(&priv->association_mode, 0,
 			sizeof(priv->association_mode));
 		memset(&priv->bss_params, 0, sizeof(priv->bss_params));
@@ -1660,8 +1724,22 @@ int xradio_enable_listening(struct xradio_vif *priv,
 	struct xradio_common *hw_priv = xrwl_vifpriv_to_hwpriv(priv);
 	struct wsm_start start = {
 		.mode = WSM_START_MODE_P2P_DEV | (priv->if_id << 4),
+#ifdef SUPPORT_HT40
+		.PhyModeCfg.BandCfg = (chan->band == NL80211_BAND_5GHZ) ?
+				WSM_PHY_BAND_5G : WSM_PHY_BAND_2_4G,
+		.PhyModeCfg.ModemFlags = (chan->band == NL80211_BAND_5GHZ) ?
+				(MODEM_F_A_OFDM | MODEM_F_N_OFDM) :
+				(MODEM_F_B_DSSS | MODEM_F_A_OFDM | MODEM_F_N_OFDM),
+		.PhyModeCfg.ChWidthCfg  = CHAN_WIDTH_20MHz,
+		.PhyModeCfg.PriChCfg    = PRIMARY_CH_1ST,
+		.PhyModeCfg.SGI_Enable  = false,
+		.PhyModeCfg.STBC_Enable = false,
+		.PhyModeCfg.GF_Enable   = false,
+		.PhyModeCfg.PreambleCfg = WSM_JOIN_PREAMBLE_LONG,
+#else
 		.band = (chan->band == NL80211_BAND_5GHZ) ?
 				WSM_PHY_BAND_5G : WSM_PHY_BAND_2_4G,
+#endif
 		.channelNumber = chan->hw_value,
 		.beaconInterval = 100,
 		.DTIMPeriod = 1,
@@ -2093,12 +2171,25 @@ int xradio_set_arpreply(struct ieee80211_hw *hw, struct ieee80211_vif *vif)
 	u32 framehdrlen, encrypthdr, encrypttailsize, framebdylen = 0;
 	bool encrypt = false;
 	int ret = 0;
+#ifdef SUPPORT_HT40
+	struct template_frame_hdr *tmp_hdr = NULL;
+#else
 	u8 *template_frame = NULL;
+#endif
 	struct ieee80211_hdr_3addr *dot11hdr = NULL;
 	struct ieee80211_snap_hdr *snaphdr = NULL;
 	struct arphdr *arp_hdr = NULL;
 
 
+#ifdef SUPPORT_HT40
+	tmp_hdr = kzalloc(MAX_ARP_REPLY_TEMPLATE_SIZE, GFP_KERNEL);
+	if (!tmp_hdr) {
+		sta_printk(XRADIO_DBG_ERROR, "Template frame memory failed\n");
+		ret = -ENOMEM;
+		goto exit_p;
+	}
+	dot11hdr = (struct ieee80211_hdr_3addr *)&tmp_hdr[1];
+#else
 	template_frame = kzalloc(MAX_ARP_REPLY_TEMPLATE_SIZE, GFP_KERNEL);
 	if (!template_frame) {
 		sta_printk(XRADIO_DBG_ERROR, "Template frame memory failed\n");
@@ -2106,6 +2197,7 @@ int xradio_set_arpreply(struct ieee80211_hw *hw, struct ieee80211_vif *vif)
 		goto exit_p;
 	}
 	dot11hdr = (struct ieee80211_hdr_3addr *)&template_frame[4];
+#endif
 	
 	framehdrlen = sizeof(*dot11hdr);
 	if ((priv->vif->type == NL80211_IFTYPE_AP) && priv->vif->p2p)
@@ -2196,6 +2288,17 @@ int xradio_set_arpreply(struct ieee80211_hw *hw, struct ieee80211_vif *vif)
 	framebdylen += encrypttailsize;
 	
 	/* Filling the Template Frame Hdr */
+#ifdef SUPPORT_HT40
+	tmp_hdr->frame_type = __cpu_to_le16(WSM_FRAME_TYPE_ARP_REPLY);
+	tmp_hdr->rate_entry = __cpu_to_le16(XRADIO_INVALID_RATE_ENTRY);
+	tmp_hdr->frmlen = __cpu_to_le32(framehdrlen + framebdylen);
+
+	ret = WARN_ON(wsm_write_mib(hw_priv, WSM_MIB_ID_TEMPLATE_FRAME,
+	                              (void *)tmp_hdr,
+	                              (framehdrlen + framebdylen + sizeof(*tmp_hdr)),
+	                              priv->if_id));
+	kfree(tmp_hdr);
+#else
 	template_frame[0] = WSM_FRAME_TYPE_ARP_REPLY; /* Template frame type */
 	template_frame[1] = 0xFF; /* Rate to be fixed */
 	((u16 *)&template_frame[2])[0] = framehdrlen + framebdylen;
@@ -2204,6 +2307,7 @@ int xradio_set_arpreply(struct ieee80211_hw *hw, struct ieee80211_vif *vif)
 	                              template_frame, (framehdrlen+framebdylen+4), 
 	                              priv->if_id));
 	kfree(template_frame);
+#endif
 exit_p:
 	return ret;
 }
diff --git a/tx.c b/tx.c
index fd31541..02479f8 100644
--- a/tx.c
+++ b/tx.c
@@ -12,6 +12,7 @@
 #include <net/mac80211.h>
 #include <linux/etherdevice.h>
 #include <linux/skbuff.h>
+#include <linux/unaligned.h>
 
 #include "xradio.h"
 #include "wsm.h"
@@ -22,9 +23,11 @@
 #include "common.h"
 #include "p2p.h"
 
+#ifndef SUPPORT_HT40
 #define B_RATE_INDEX   0     //11b rate for important short frames in 2.4G.
 #define AG_RATE_INDEX  6     //11a/g rate for important short frames in 5G.
 #define XRADIO_INVALID_RATE_ID (0xFF)
+#endif
 
 /* rate should fall quickly to avoid dropping frames by aps.
  * Add by yangfh 2014-9-22 13:39:57
@@ -45,6 +48,74 @@ static const struct ieee80211_rate *
 xradio_get_tx_rate(const struct xradio_common *hw_priv,
 		   const struct ieee80211_tx_rate *rate);
 
+#ifdef SUPPORT_HT40
+const u8 LegacyRxedRateLut[2][14] = {
+	{ 0, 1, 2, 3, 0, 0, 4, 5, 6, 7, 8, 9, 10, 11 },
+	{ 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7 },
+};
+
+static inline u8 xradio_rate_to_entry_idx(u8 flags, u8 hw_value)
+{
+	if (flags & IEEE80211_TX_RC_MCS)
+		return hw_value - MCS_RATES_OFF;
+	return hw_value;
+}
+
+u16 xradio_get_rate_entry(const struct xradio_common *hw_priv,
+			  u8 Bandwidth, u16 FormatFlag, u8 hw_value)
+{
+	u16 rate_entry = XRADIO_INVALID_RATE_ENTRY;
+	u8 modem_type = 0;
+	s8 rate_idx = hw_value;
+
+	if (rate_idx <= MAX_RATES_IDX) {
+		if (rate_idx >= MCS_RATES_OFF) {
+			rate_idx -= MCS_RATES_OFF;
+			modem_type = RATE_MODEM_HTOFDM;
+		}
+		rate_entry = rate_idx << RATEINDEX_SHIFT;
+		rate_entry |= (modem_type & MODEMTYPE_MASK) << MODEMTYPE_SHIFT;
+		rate_entry |= (Bandwidth & BANDWIDTH_MASK) << BANDWIDTH_SHIFT;
+		rate_entry |= (FormatFlag & RATE_F_MASK);
+	}
+	return rate_entry;
+}
+
+static void xradio_get_ieee80211_tx_rate(struct xradio_common *hw_priv,
+					 u16 RateEntry,
+					 struct ieee80211_tx_rate *rates)
+{
+	u8 ridx = GET_RATE_ENTRY_RATEINDEX(RateEntry);
+
+	rates->flags = 0;
+	if (ridx == FW_RATE_USE_DEFAULT) {
+		rates->idx = -1;
+		rates->count = 0;
+		return;
+	}
+
+	if (GET_RATE_ENTRY_MODEM(RateEntry) == FW_RATE_MODEM_HTOFDM) {
+		rates->idx = ridx;
+		rates->count = GET_RATE_ENTRY_MAXRETRY(RateEntry);
+		rates->flags = IEEE80211_TX_RC_MCS;
+
+		if (GET_RATE_ENTRY_BANDWIDTH(RateEntry) == FW_RATE_BW_40M)
+			rates->flags |= IEEE80211_TX_RC_40_MHZ_WIDTH;
+		if (GET_RATE_ENTRY_FLAGS(RateEntry) & FW_RATE_F_GF)
+			rates->flags |= IEEE80211_TX_RC_GREEN_FIELD;
+		if (GET_RATE_ENTRY_FLAGS(RateEntry) & FW_RATE_F_SGI)
+			rates->flags |= IEEE80211_TX_RC_SHORT_GI;
+	} else {
+		u8 bidx = (hw_priv->channel->band == NL80211_BAND_5GHZ) ? 1 : 0;
+		rates->idx = (ridx < 14) ? LegacyRxedRateLut[bidx][ridx] : 0;
+		rates->count = GET_RATE_ENTRY_MAXRETRY(RateEntry);
+
+		if (GET_RATE_ENTRY_FLAGS(RateEntry) & FW_RATE_F_SPRE)
+			rates->flags |= IEEE80211_TX_RC_USE_SHORT_PREAMBLE;
+	}
+}
+#endif
+
 /* ******************************************************************** */
 /* TX policy cache implementation					*/
 
@@ -92,6 +163,73 @@ static void xradio_check_prov_desc_req(struct xradio_common *hw_priv,
 }
 
 //modified by yangfh
+#ifdef SUPPORT_HT40
+static void tx_policy_build(struct xradio_vif *priv,
+	/* [out] */ struct tx_policy *policy,
+	struct ieee80211_tx_rate *rates, size_t count)
+{
+	struct xradio_common *hw_priv = xrwl_vifpriv_to_hwpriv(priv);
+	const struct ieee80211_rate *tmp_rate;
+	size_t i, max_cnt = min_t(size_t, count, MAX_RATES_STAGE);
+
+	BUG_ON(rates[0].idx < 0);
+	memset(policy, 0, sizeof(*policy));
+
+	for (i = 0; i < max_cnt; ++i) {
+		u8 entry_idx;
+		u8 modem_type = RATE_MODEM_LEGACY;
+		u8 bandwidth = RATE_BANDWIDTH_20M;
+		u8 flag = rates[i].flags;
+		u8 retries;
+		u16 entry;
+
+		if (rates[i].idx < 0 || !rates[i].count)
+			break;
+
+		tmp_rate = xradio_get_tx_rate(hw_priv, &rates[i]);
+		if (!tmp_rate)
+			break;
+
+		retries = rates[i].count;
+		if (unlikely(retries > 0x0F))
+			rates[i].count = retries = 0x0F;
+
+		entry_idx = xradio_rate_to_entry_idx(flag, tmp_rate->hw_value);
+		entry = ((entry_idx & 0xf) << RATEINDEX_SHIFT) | (retries & 0xf);
+
+		if (flag & IEEE80211_TX_RC_MCS)
+			modem_type = RATE_MODEM_HTOFDM;
+		if (flag & IEEE80211_TX_RC_40_MHZ_WIDTH)
+			bandwidth = RATE_BANDWIDTH_40M;
+
+		entry |= (modem_type << MODEMTYPE_SHIFT) |
+			 (bandwidth << BANDWIDTH_SHIFT);
+		entry |= MAKE_PREAMBLE_S(flag & IEEE80211_TX_RC_USE_SHORT_PREAMBLE);
+		entry |= MAKE_SGI(flag & IEEE80211_TX_RC_SHORT_GI);
+		if (priv->association_mode.PhyModeCfg.GF_Enable &&
+		    modem_type == RATE_MODEM_HTOFDM &&
+		    !(GET_RATE_ENTRY_FLAGS(entry) & FW_RATE_F_SGI))
+			entry |= MAKE_GF(1);
+		entry |= MAKE_STBC(0);
+
+		policy->rate_entrys[i] = __cpu_to_le16(entry);
+		policy->defined++;
+		policy->retry_count += retries;
+	}
+}
+
+static inline bool tx_policy_is_equal(const struct tx_policy *wanted,
+				      const struct tx_policy *cached)
+{
+	size_t count = wanted->defined << 1;
+
+	if (wanted->defined != cached->defined)
+		return false;
+	if (count && memcmp(wanted->raw, cached->raw, count))
+		return false;
+	return true;
+}
+#else
 static void tx_policy_build(const struct xradio_common *hw_priv,
 	/* [out] */ struct tx_policy *policy,
 	struct ieee80211_tx_rate *rates, size_t count)
@@ -175,6 +313,7 @@ static inline bool tx_policy_is_equal(const struct tx_policy *wanted,
 {
 	return !memcmp(wanted->raw, cached->raw, 12);
 }
+#endif
 
 static int tx_policy_find(struct tx_policy_cache *cache,
 				const struct tx_policy *wanted)
@@ -230,16 +369,32 @@ void tx_policy_init(struct xradio_common *hw_priv)
 		list_add(&cache->cache[i].link, &cache->free);
 }
 
-static int tx_policy_get(struct xradio_common *hw_priv,
+static int tx_policy_get(struct xradio_vif *priv,
 		  struct ieee80211_tx_rate *rates,
 		  u8 use_bg_rate, bool *renew)
 {
 	int idx;
+	struct xradio_common *hw_priv = xrwl_vifpriv_to_hwpriv(priv);
 	struct tx_policy_cache *cache = &hw_priv->tx_policy_cache;
 	struct tx_policy wanted;
 
 
 	if(use_bg_rate) {
+#ifdef SUPPORT_HT40
+		u16 entry;
+
+		memset(&wanted, 0, sizeof(wanted));
+		wanted.retry_count = (hw_priv->short_frame_max_tx_count & 0xf);
+		wanted.defined = 1;
+		entry = (((use_bg_rate & 0xf) << 4) | (wanted.retry_count & 0xf));
+		entry |= ((RATE_MODEM_LEGACY << MODEMTYPE_SHIFT) |
+			  (RATE_BANDWIDTH_20M << BANDWIDTH_SHIFT));
+		entry |= MAKE_PREAMBLE_S(rates[0].flags &
+					 IEEE80211_TX_RC_USE_SHORT_PREAMBLE);
+		wanted.rate_entrys[0] = __cpu_to_le16(entry);
+		txrx_printk(XRADIO_DBG_NIY, "[TX policy] robust rate=0x%04x\n",
+			    entry);
+#else
 		u8 rate  = (u8)(use_bg_rate & 0x3f);
 		u8 shitf = ((rate&0x7)<<2);
 		u8 off   = (rate>>3);
@@ -247,8 +402,14 @@ static int tx_policy_get(struct xradio_common *hw_priv,
 		wanted.retry_count = (hw_priv->short_frame_max_tx_count&0xf);
 		wanted.tbl[off] = wanted.retry_count<<shitf;
 		txrx_printk(XRADIO_DBG_NIY, "[TX policy] robust rate=%d\n", rate);
-	} else
+#endif
+	} else {
+#ifdef SUPPORT_HT40
+		tx_policy_build(priv, &wanted, rates, IEEE80211_TX_MAX_RATES);
+#else
 		tx_policy_build(hw_priv, &wanted, rates, IEEE80211_TX_MAX_RATES);
+#endif
+	}
 
 	spin_lock_bh(&cache->lock);
 	idx = tx_policy_find(cache, &wanted);
@@ -342,8 +503,13 @@ static int tx_policy_upload(struct xradio_common *hw_priv)
 			 *          rate retry counting but not as a retry
 			 *          attempt */
 			dst->policyFlags = BIT(2) | BIT(3);
+#ifdef SUPPORT_HT40
+			memcpy(dst->rate_entrys, src->rate_entrys,
+					sizeof(dst->rate_entrys));
+#else
 			memcpy(dst->rateCountIndices, src->tbl,
 					sizeof(dst->rateCountIndices));
+#endif
 			src->uploaded = 1;
 			++arg.hdr.numTxRatePolicies;
 		}
@@ -628,13 +794,12 @@ xradio_tx_h_align(struct xradio_vif *priv, struct xradio_txinfo *t,
 static int
 xradio_tx_h_action(struct xradio_vif *priv, struct xradio_txinfo *t)
 {
-	struct ieee80211_mgmt *mgmt = (struct ieee80211_mgmt *)t->hdr;
-
-	if (ieee80211_is_action(t->hdr->frame_control) &&
-			mgmt->u.action.category == WLAN_CATEGORY_BACK)
-		return 1;
-	else
+	if (!ieee80211_is_action(t->hdr->frame_control) ||
+	    ieee80211_has_protected(t->hdr->frame_control))
 		return 0;
+	if (t->skb->len <= t->hdrlen)
+		return 0;
+	return t->skb->data[t->hdrlen] == WLAN_CATEGORY_BACK;
 }
 
 /* Add WSM header */
@@ -656,6 +821,9 @@ xradio_tx_h_wsm(struct xradio_vif *priv, struct xradio_txinfo *t)
 	wsm = (struct wsm_tx *)skb_push(t->skb, sizeof(struct wsm_tx));
 	t->txpriv.offset += sizeof(struct wsm_tx);
 	memset(wsm, 0, sizeof(*wsm));
+#ifdef SUPPORT_HT40
+	wsm->DataOffset = t->txpriv.offset;
+#endif
 	wsm->hdr.len = __cpu_to_le16(t->skb->len);
 	wsm->hdr.id  = __cpu_to_le16(0x0004);
 	wsm->queueId = (t->txpriv.raw_link_id << 2) | wsm_queue_id_to_wsm(t->queue);
@@ -681,10 +849,10 @@ xradio_tx_h_bt(struct xradio_vif *priv, struct xradio_txinfo *t, struct wsm_tx *
 	if (unlikely(ieee80211_is_nullfunc(t->hdr->frame_control)))
 		priority = WSM_EPTA_PRIORITY_MGT;
 	else if (ieee80211_is_data(t->hdr->frame_control)) {
-		/* Skip LLC SNAP header (+6) */
-		u8 *payload = &t->skb->data[t->hdrlen];
-		u16 *ethertype = (u16 *) &payload[6];
-		if (unlikely(*ethertype == __be16_to_cpu(ETH_P_PAE)))
+		/* wsm_tx was pushed onto skb->data; skip it plus 802.11 hdr/IV/align + LLC (+6) */
+		size_t off = sizeof(struct wsm_tx) + t->hdrlen;
+		if (t->skb->len >= off + 8 &&
+		    unlikely(get_unaligned_be16(&t->skb->data[off + 6]) == ETH_P_PAE))
 			priority = WSM_EPTA_PRIORITY_EAPOL;
 	} else if (unlikely(ieee80211_is_assoc_req(t->hdr->frame_control) ||
 		ieee80211_is_reassoc_req(t->hdr->frame_control))) {
@@ -720,7 +888,11 @@ xradio_tx_h_bt(struct xradio_vif *priv, struct xradio_txinfo *t, struct wsm_tx *
 	txrx_printk(XRADIO_DBG_MSG, "[TX] EPTA priority %d.\n",
 		priority);
 
+#ifdef SUPPORT_HT40
+	wsm->EptaPriority = priority;
+#else
 	wsm->flags |= priority << 1;
+#endif
 }
 
 static int
@@ -731,12 +903,17 @@ xradio_tx_h_rate_policy(struct xradio_common *hw_priv, struct xradio_txinfo *t,
 	struct xradio_vif *priv =
 				xrwl_get_vif_from_ieee80211(t->tx_info->control.vif);
 
-	t->txpriv.rate_id = tx_policy_get(hw_priv,
+	t->txpriv.rate_id = tx_policy_get(priv,
 		t->tx_info->control.rates, t->txpriv.use_bg_rate,
 		&tx_policy_renew);
 	if (t->txpriv.rate_id == XRADIO_INVALID_RATE_ID)
 		return -EFAULT;
 
+#ifdef SUPPORT_HT40
+	wsm->TxPolicyIndex = t->txpriv.rate_id;
+	wsm->TxRateEntry =
+		hw_priv->tx_policy_cache.cache[t->txpriv.rate_id].policy.rate_entrys[0];
+#else
 	wsm->flags |= t->txpriv.rate_id << 4;
 	t->rate = xradio_get_tx_rate(hw_priv, &t->tx_info->control.rates[0]);
 	if (t->txpriv.use_bg_rate)
@@ -752,6 +929,7 @@ xradio_tx_h_rate_policy(struct xradio_common *hw_priv, struct xradio_txinfo *t,
 			wsm->htTxParameters |=
 				__cpu_to_le32(WSM_HT_TX_MIXED);
 	}
+#endif
 
 	if (tx_policy_renew) {
 		txrx_printk(XRADIO_DBG_MSG, "[TX] TX policy renew.\n");
@@ -983,7 +1161,9 @@ void xradio_tx(struct ieee80211_hw *dev, struct ieee80211_tx_control *control, s
 		goto drop;
 	}
 
+#ifndef SUPPORT_HT40
 	wsm->flags |= flags;
+#endif
 	xradio_tx_h_bt(priv, &t, wsm);
 	ret = xradio_tx_h_rate_policy(hw_priv, &t, wsm);
 	if (ret) {
@@ -1055,8 +1235,13 @@ void xradio_tx_confirm_cb(struct xradio_common *hw_priv,
 		return;
 	}
 
+#ifdef SUPPORT_HT40
+	dev_dbg(hw_priv->pdev, "vif %d: tx confirm status=%d, retry=%d, lastRate=0x%04x\n",
+			priv->if_id, arg->status, arg->ackFailures, arg->txedRateEntry);
+#else
 	dev_dbg(hw_priv->pdev, "vif %d: tx confirm status=%d, retry=%d, lastRate=%d\n",
 			priv->if_id, arg->status, arg->ackFailures, arg->txedRate);
+#endif
 
 	if ((arg->status == WSM_REQUEUE) &&
 	    (arg->flags & WSM_TX_STATUS_REQUEUE)) {
@@ -1092,10 +1277,12 @@ void xradio_tx_confirm_cb(struct xradio_common *hw_priv,
 		struct ieee80211_tx_info *tx = IEEE80211_SKB_CB(skb);
 		struct ieee80211_hdr *frame = (struct ieee80211_hdr *)&skb->data[txpriv->offset];
 		int tx_count = arg->ackFailures;
+#ifndef SUPPORT_HT40
 		u8 ht_flags = IEEE80211_TX_RC_MCS;
 		s8 success_idx = -1;
 		u8 rate_num = 0;
 		int i;
+#endif
 
 		//yangfh add to reset if_0 in firmware when STA-unjoined,
 		//fix the errors when switch APs in combo mode.
@@ -1111,8 +1298,10 @@ void xradio_tx_confirm_cb(struct xradio_common *hw_priv,
 			}
 		}
 
+#ifndef SUPPORT_HT40
 		if (priv->association_mode.greenfieldMode)
 			ht_flags |= IEEE80211_TX_RC_GREEN_FIELD;
+#endif
 
 		//bss loss confirm.
 		if (unlikely(priv->bss_loss_status == XRADIO_BSS_LOSS_CONFIRMING &&
@@ -1150,6 +1339,56 @@ void xradio_tx_confirm_cb(struct xradio_common *hw_priv,
 		tx->status.ampdu_len = 1;
 		tx->status.ampdu_ack_len = 1;
 
+#ifdef SUPPORT_HT40
+		if (txpriv->use_bg_rate) {
+			int k;
+
+			tx->status.rates[0].count = arg->ackFailures + 1;
+			tx->status.rates[0].idx = 0;
+			tx->status.rates[0].flags = 0;
+			for (k = 1; k < IEEE80211_TX_MAX_RATES; ++k) {
+				tx->status.rates[k].idx = -1;
+				tx->status.rates[k].count = 0;
+				tx->status.rates[k].flags = 0;
+			}
+		} else {
+			u8 rate_try_idx;
+			u8 break_idx = 0;
+			bool is_find = false;
+			bool is_break = false;
+
+			for (rate_try_idx = 0; rate_try_idx < IEEE80211_TX_MAX_RATES; rate_try_idx++) {
+				if (!is_break)
+					break_idx = rate_try_idx;
+				if (GET_RATE_ENTRY_RATEINDEX(arg->RateTry[rate_try_idx]) == FW_RATE_USE_DEFAULT)
+					is_break = true;
+				if (is_break) {
+					tx->status.rates[rate_try_idx].idx = -1;
+					tx->status.rates[rate_try_idx].count = 0;
+					tx->status.rates[rate_try_idx].flags = 0;
+				} else {
+					xradio_get_ieee80211_tx_rate(hw_priv,
+						arg->RateTry[rate_try_idx],
+						&tx->status.rates[rate_try_idx]);
+					if (!arg->status && !is_find &&
+					    ((arg->RateTry[rate_try_idx] & 0xFFF0) ==
+					     (arg->txedRateEntry & 0xFFF0))) {
+						tx->status.rates[rate_try_idx].count++;
+						is_find = true;
+					}
+				}
+			}
+
+			if (!arg->status && !is_find) {
+				if (!is_break)
+					break_idx = IEEE80211_TX_MAX_RATES - 1;
+				xradio_get_ieee80211_tx_rate(hw_priv,
+					arg->txedRateEntry,
+					&tx->status.rates[break_idx]);
+				tx->status.rates[break_idx].count = 1;
+			}
+		}
+#else
 		txrx_printk(XRADIO_DBG_NIY,"rate_try: %08x, %08x, %08x\n", 
 				         arg->rate_try[2], arg->rate_try[1], arg->rate_try[0]);
 		
@@ -1210,6 +1449,7 @@ rate_table_full:
 			tx->status.rates[rate_num].count = 0;
 			tx->status.rates[rate_num].flags = 0;
 		}
+#endif
 
 		dev_dbg(hw_priv->pdev, "[TX retries] Feedback: " \
 		"%d:%d (0x%x), %d:%d (0x%x), %d:%d (0x%x), %d:%d (0x%x)\n",
diff --git a/tx.h b/tx.h
index 2c276b4..be0b626 100644
--- a/tx.h
+++ b/tx.h
@@ -22,11 +22,97 @@
 /* extern */ struct xradio_txpriv;
 /* extern */ struct xradio_vif;
 
+#ifdef SUPPORT_HT40
+/* ModemType in RateEntry */
+#define MODEMTYPE_SHIFT     14
+#define MODEMTYPE_MASK      0x03
+#define RATE_MODEM_LEGACY   0x00
+#define RATE_MODEM_HTOFDM   0x01
+#define RATE_MODEM_VHTOFDM  0x02
+
+/* Bandwidth in RateEntry */
+#define BANDWIDTH_SHIFT     12
+#define BANDWIDTH_MASK      0x03
+#define RATE_BANDWIDTH_20M  0x00
+#define RATE_BANDWIDTH_40M  0x01
+#define RATE_BANDWIDTH_80M  0x02
+
+/* FormatFlag in RateEntry flags */
+#define RATE_F_MASK         0x0F00
+#define RATE_F_PREAMBLE_S   0x0100
+#define RATE_F_SGI          0x0200
+#define RATE_F_GF           0x0400
+#define RATE_F_STBC         0x0800
+
+#define MAKE_PREAMBLE_S(b)   ((!!(b))<<8)
+#define MAKE_SGI(b)          ((!!(b))<<9)
+#define MAKE_GF(b)           ((!!(b))<<10)
+#define MAKE_STBC(b)         ((!!(b))<<11)
+
+#define RATEINDEX_SHIFT     4
+#define RATEINDEX_MASK      0xf
+
+#define MCS_RATES_OFF  14
+#define MAX_RATES_IDX  21
+#define A_RATES_OFF    6
+#define B_RATE_INDEX   0
+#define AG_RATE_INDEX  A_RATES_OFF
+
+#define XRADIO_INVALID_RATE_ID     (0xFF)
+#define XRADIO_INVALID_RATE_ENTRY   0x00F0
+
+/* ModemType in RateEntry */
+#define FW_RATE_MODEM_SHIFT     14
+#define FW_RATE_MODEM_MASK      0xC000
+#define FW_RATE_MODEM_LEGACY    0x00
+#define FW_RATE_MODEM_HTOFDM    0x01
+#define FW_RATE_MODEM_VHTOFDM   0x02
+
+/* Bandwidth in RateEntry */
+#define FW_RATE_BW_SHIFT        12
+#define FW_RATE_BW_MASK         0x3000
+#define FW_RATE_BW_20M          0x00
+#define FW_RATE_BW_40M          0x01
+#define FW_RATE_BW_80M          0x02
+
+/* FormatFlag in RateEntry flags */
+#define FW_RATE_F_SHIFT         8
+#define FW_RATE_F_MASK          0x0F00
+#define FW_RATE_F_SPRE          0x1
+#define FW_RATE_F_SGI           0x2
+#define FW_RATE_F_GF            0x4
+#define FW_RATE_F_STBC          0x8
+
+/* RateIndex */
+#define FW_RATE_INDEX_SHIFT     4
+#define FW_RATE_INDEX_MASK      0x00F0
+#define FW_RATE_USE_DEFAULT     0xF
+
+/* MaxRetry */
+#define FW_RATE_MAXRETRY_SHIFT  0
+#define FW_RATE_MAXRETRY_MASK   0x000F
+
+#define GET_RATE_ENTRY_MODEM(_RateEntry)	(((_RateEntry)&FW_RATE_MODEM_MASK)>>FW_RATE_MODEM_SHIFT)
+#define GET_RATE_ENTRY_BANDWIDTH(_RateEntry)	(((_RateEntry)&FW_RATE_BW_MASK)>>FW_RATE_BW_SHIFT)
+#define GET_RATE_ENTRY_FLAGS(_RateEntry)	(((_RateEntry)&FW_RATE_F_MASK)>>FW_RATE_F_SHIFT)
+#define GET_RATE_ENTRY_RATEINDEX(_RateEntry)	(((_RateEntry)&FW_RATE_INDEX_MASK)>>FW_RATE_INDEX_SHIFT)
+#define GET_RATE_ENTRY_MAXRETRY(_RateEntry)	(((_RateEntry)&FW_RATE_MAXRETRY_MASK)>>FW_RATE_MAXRETRY_SHIFT)
+
+extern const u8 LegacyRxedRateLut[2][14];
+u16 xradio_get_rate_entry(const struct xradio_common *hw_priv,
+			  u8 Bandwidth, u16 FormatFlag, u8 hw_value);
+#endif
+
 struct tx_policy {
 	union {
+#ifdef SUPPORT_HT40
+		__le16 rate_entrys[MAX_RATES_STAGE];
+#else
 		__le32 tbl[3];
+#endif
 		u8 raw[12];
 	};
+	u8  defined;		/* number of valid rate entries */
 	u8  usage_count;	/* --// -- */
 	u8  retry_count;	/* --// -- */
 	u8  uploaded;
@@ -37,7 +123,11 @@ struct tx_policy_cache_entry {
 	struct list_head link;
 };
 
+#ifdef SUPPORT_HT40
+#define TX_POLICY_CACHE_SIZE	(16)
+#else
 #define TX_POLICY_CACHE_SIZE	(8)
+#endif
 struct tx_policy_cache {
 	struct tx_policy_cache_entry cache[TX_POLICY_CACHE_SIZE];
 	struct list_head used;
diff --git a/wsm.c b/wsm.c
index ea73770..e52cd8c 100644
--- a/wsm.c
+++ b/wsm.c
@@ -452,6 +452,16 @@ int wsm_scan(struct xradio_common *hw_priv, const struct wsm_scan *arg,
 	wsm_oper_lock(hw_priv);
 	wsm_cmd_lock(hw_priv);
 
+#ifdef SUPPORT_HT40
+	WSM_PUT8(buf, arg->band);
+	WSM_PUT8(buf, arg->scanFlags);
+	WSM_PUT16(buf, arg->TransmitRateEntry);
+	WSM_PUT32(buf, arg->autoScanInterval);
+	WSM_PUT8(buf, arg->numOfProbeRequests);
+	WSM_PUT8(buf, arg->numOfChannels);
+	WSM_PUT8(buf, arg->numOfSSIDs);
+	WSM_PUT8(buf, arg->probeDelay);
+#else
 	WSM_PUT8(buf, arg->band);
 	WSM_PUT8(buf, arg->scanType);
 	WSM_PUT8(buf, arg->scanFlags);
@@ -461,6 +471,7 @@ int wsm_scan(struct xradio_common *hw_priv, const struct wsm_scan *arg,
 	WSM_PUT8(buf, arg->numOfChannels);
 	WSM_PUT8(buf, arg->numOfSSIDs);
 	WSM_PUT8(buf, arg->probeDelay);
+#endif
 
 	for (i = 0; i < arg->numOfChannels; ++i) {
 		WSM_PUT16(buf, arg->ch[i].number);
@@ -510,6 +521,21 @@ static int wsm_tx_confirm(struct xradio_common *hw_priv,
 {
 	struct wsm_tx_confirm tx_confirm;
 
+#ifdef SUPPORT_HT40
+	tx_confirm.packetID = WSM_GET32(buf);
+	tx_confirm.status = WSM_GET32(buf);
+	tx_confirm.txedRateEntry = WSM_GET16(buf);
+	tx_confirm.ackFailures = WSM_GET8(buf);
+	tx_confirm.flags = WSM_GET8(buf);
+	tx_confirm.RateTry[0] = WSM_GET16(buf);
+	tx_confirm.RateTry[1] = WSM_GET16(buf);
+	tx_confirm.RateTry[2] = WSM_GET16(buf);
+	tx_confirm.RateTry[3] = WSM_GET16(buf);
+	tx_confirm.RateTry[4] = WSM_GET16(buf);
+	tx_confirm.RateTry[5] = WSM_GET16(buf);
+	tx_confirm.mediaDelay = WSM_GET32(buf);
+	tx_confirm.txQueueDelay = WSM_GET32(buf);
+#else
 	tx_confirm.packetID = WSM_GET32(buf);
 	tx_confirm.status = WSM_GET32(buf);
 	tx_confirm.txedRate = WSM_GET8(buf);
@@ -520,6 +546,7 @@ static int wsm_tx_confirm(struct xradio_common *hw_priv,
 	tx_confirm.rate_try[2] = WSM_GET32(buf);
 	tx_confirm.mediaDelay = WSM_GET32(buf);
 	tx_confirm.txQueueDelay = WSM_GET32(buf);
+#endif
 
 	if (is_hardware_xradio(hw_priv)) {
 		/* TODO:COMBO:linkID will be stored in packetID*/
@@ -604,6 +631,20 @@ int wsm_join(struct xradio_common *hw_priv, struct wsm_join *arg,
 	wsm_oper_lock(hw_priv);
 	wsm_cmd_lock(hw_priv);
 
+#ifdef SUPPORT_HT40
+	WSM_PUT16(buf, *(u16 *)(&arg->PhyModeCfg));
+	WSM_PUT16(buf, arg->channelNumber);
+	WSM_PUT(buf, &arg->bssid[0], sizeof(arg->bssid));
+	WSM_PUT16(buf, arg->atimWindow);
+	WSM_PUT8(buf, arg->mode);
+	WSM_PUT8(buf, arg->probeForJoin);
+	WSM_PUT8(buf, arg->dtimPeriod);
+	WSM_PUT8(buf, arg->flags);
+	WSM_PUT32(buf, arg->ssidLength);
+	WSM_PUT(buf, &arg->ssid[0], sizeof(arg->ssid));
+	WSM_PUT32(buf, arg->beaconInterval);
+	WSM_PUT32(buf, arg->basicRateSet);
+#else
 	WSM_PUT8(buf, arg->mode);
 	WSM_PUT8(buf, arg->band);
 	WSM_PUT16(buf, arg->channelNumber);
@@ -617,6 +658,7 @@ int wsm_join(struct xradio_common *hw_priv, struct wsm_join *arg,
 	WSM_PUT(buf, &arg->ssid[0], sizeof(arg->ssid));
 	WSM_PUT32(buf, arg->beaconInterval);
 	WSM_PUT32(buf, arg->basicRateSet);
+#endif
 
 	hw_priv->tx_burst_idx = -1;
 	ret = wsm_cmd_send(hw_priv, buf, arg, 0x000B, WSM_CMD_JOIN_TIMEOUT,
@@ -856,6 +898,18 @@ int wsm_start(struct xradio_common *hw_priv, const struct wsm_start *arg,
 
 	wsm_cmd_lock(hw_priv);
 
+#ifdef SUPPORT_HT40
+	WSM_PUT16(buf, *(u16 *)(&arg->PhyModeCfg));
+	WSM_PUT16(buf, arg->channelNumber);
+	WSM_PUT32(buf, arg->CTWindow);
+	WSM_PUT32(buf, arg->beaconInterval);
+	WSM_PUT8(buf, arg->mode);
+	WSM_PUT8(buf, arg->DTIMPeriod);
+	WSM_PUT8(buf, arg->probeDelay);
+	WSM_PUT8(buf, arg->ssidLength);
+	WSM_PUT(buf, arg->ssid, sizeof(arg->ssid));
+	WSM_PUT32(buf, arg->basicRateSet);
+#else
 	WSM_PUT8(buf, arg->mode);
 	WSM_PUT8(buf, arg->band);
 	WSM_PUT16(buf, arg->channelNumber);
@@ -867,6 +921,7 @@ int wsm_start(struct xradio_common *hw_priv, const struct wsm_start *arg,
 	WSM_PUT8(buf, arg->ssidLength);
 	WSM_PUT(buf, arg->ssid, sizeof(arg->ssid));
 	WSM_PUT32(buf, arg->basicRateSet);
+#endif
 
 	hw_priv->tx_burst_idx = -1;
 	ret = wsm_cmd_send(hw_priv, buf, NULL, 0x0017, WSM_CMD_START_TIMEOUT,
@@ -1336,9 +1391,18 @@ static int wsm_receive_indication(struct xradio_common *hw_priv,
 
 		rx.status = WSM_GET32(buf);
 		rx.channelNumber = WSM_GET16(buf);
+#ifdef SUPPORT_HT40
+		rx.rxedRateEntry = WSM_GET16(buf);
+		rx.Reserved[0] = WSM_GET8(buf);
+		rx.Reserved[1] = WSM_GET8(buf);
+		rx.Reserved[2] = WSM_GET8(buf);
+		rx.rcpiRssi = WSM_GET8(buf);
+		rx.flags = WSM_GET32(buf);
+#else
 		rx.rxedRate = WSM_GET8(buf);
 		rx.rcpiRssi = WSM_GET8(buf);
 		rx.flags = WSM_GET32(buf);
+#endif
 
 		/* TODO:COMBO: Frames received from scanning are received
 		* with interface ID == 2 */
diff --git a/wsm.h b/wsm.h
index cec2082..9500f10 100644
--- a/wsm.h
+++ b/wsm.h
@@ -341,11 +341,20 @@ struct xradio_common;
 #define WSM_START_MODE_P2P_DEV		(2)	/* P2P device */
 
 /* SetAssociationMode MIB flags */
+#ifdef SUPPORT_HT40
+#define WSM_ASSOCIATION_MODE_USE_PHY_MODE_CFG		(BIT(0))
+#define WSM_ASSOCIATION_MODE_USE_BASIC_RATE_SET		(BIT(1))
+#define WSM_ASSOCIATION_MODE_USE_MPDU_START_SPACING	(BIT(2))
+#define WSM_ASSOCIATION_MODE_USE_PREAMBLE_TYPE		(BIT(0))
+#define WSM_ASSOCIATION_MODE_USE_HT_MODE		(BIT(0))
+#define WSM_ASSOCIATION_MODE_SNOOP_ASSOC_FRAMES		(BIT(4))
+#else
 #define WSM_ASSOCIATION_MODE_USE_PREAMBLE_TYPE		(BIT(0))
 #define WSM_ASSOCIATION_MODE_USE_HT_MODE		(BIT(1))
 #define WSM_ASSOCIATION_MODE_USE_BASIC_RATE_SET		(BIT(2))
 #define WSM_ASSOCIATION_MODE_USE_MPDU_START_SPACING	(BIT(3))
 #define WSM_ASSOCIATION_MODE_SNOOP_ASSOC_FRAMES		(BIT(4))
+#endif
 
 /* RcpiRssiThreshold MIB flags */
 #define WSM_RCPI_RSSI_THRESHOLD_ENABLE	(BIT(0))
@@ -756,10 +765,73 @@ struct wsm_scan_complete {
 };
 
 /* 3.9 */
+#ifdef SUPPORT_HT40
+#define MODEM_F_B_DSSS		(0x01)
+#define MODEM_F_A_OFDM		(0x02)
+#define MODEM_F_N_OFDM		(0x04)
+#define MODEM_F_V_OFDM		(0x08)
+
+#define PRIMARY_CH_1ST		(0x00)
+#define PRIMARY_CH_2ND		(0x01)
+#define PRIMARY_CH_3RD		(0x02)
+#define PRIMARY_CH_4TH		(0x03)
+
+#define PREAMBLE_L		(0x00)
+#define PREAMBLE_S_L1		(0x01)
+#define PREAMBLE_S_L12		(0x02)
+
+#define CHAN_WIDTH_20MHz	(0x00)
+#define CHAN_WIDTH_10MHz	(0x01)
+#define CHAN_WIDTH_40MHz	(0x02)
+
+struct phy_mode_cfg {
+	u16	ModemFlags:4,
+		ChWidthCfg:2,
+		PriChCfg:2,
+		BandCfg:1,
+		Reserved:2,
+		STBC_Enable:1,
+		PreambleCfg:2,
+		SGI_Enable:1,
+		GF_Enable:1;
+};
+
+#define SCANTYPE_MASK    0x03
+#define SCANTYPE_SHIFT   6
+#define SCANFLAG_MASK    0x3f
+
+static inline void SET_SCAN_TYPE(u8 *flag, u8 t)
+{
+	*flag &= ~(SCANTYPE_MASK << SCANTYPE_SHIFT);
+	*flag |= (t & SCANTYPE_MASK) << SCANTYPE_SHIFT;
+}
+
+static inline void SET_SCAN_FLAG(u8 *flag, u8 f)
+{
+	*flag |= (f & SCANFLAG_MASK);
+}
+
+static inline void CLR_SCAN_FLAG(u8 *flag, u8 f)
+{
+	*flag &= ~(f & SCANFLAG_MASK);
+}
+
+#ifndef MAX_RATES_STAGE
+#define MAX_RATES_STAGE  (6)
+#endif
+#endif
+
 struct wsm_scan {
 	/* WSM_PHY_BAND_... */
 	/* [in] */ u8 band;
 
+#ifdef SUPPORT_HT40
+	/* bit7:6--WSM_SCAN_TYPE..., bit5:0--WSM_SCAN_FLAG... */
+	/* [in] */ u8 scanFlags;
+
+	/* WSM_TRANSMIT_RATE_... */
+	/* [in] */ u16 TransmitRateEntry;
+#else
 	/* WSM_SCAN_TYPE_... */
 	/* [in] */ u8 scanType;
 
@@ -768,6 +840,7 @@ struct wsm_scan {
 
 	/* WSM_TRANSMIT_RATE_... */
 	/* [in] */ u8 maxTransmitRate;
+#endif
 
 	/* Interval period in TUs that the device shall the re- */
 	/* execute the requested scan. Max value supported by the device */
@@ -815,6 +888,19 @@ struct wsm_tx_confirm {
 	/* WSM_STATUS_... */
 	/* [out] */ u32 status;
 
+#ifdef SUPPORT_HT40
+	/* [out] */ u16 txedRateEntry;
+
+	/* The number of times the frame was transmitted */
+	/* without receiving an acknowledgement. */
+	/* [out] */ u8 ackFailures;
+
+	/* WSM_TX_STATUS_... */
+	/* [out] */ u8 flags;
+
+	/* rate feed back */
+	/* [out] */ u16 RateTry[MAX_RATES_STAGE];
+#else
 	/* WSM_TRANSMIT_RATE_... */
 	/* [out] */ u8 txedRate;
 
@@ -827,6 +913,7 @@ struct wsm_tx_confirm {
 	
 	//rate feed back, add by yangfh
 	/* [out] */ u32 rate_try[3];
+#endif
 
 	/* The total time in microseconds that the frame spent in */
 	/* the WLAN device before transmission as completed. */
@@ -853,6 +940,38 @@ struct wsm_tx_confirm {
  * - [in]: xradio_tx must fill this field.
  * - [wsm]: the field is filled by low-level WSM.
  */
+#ifdef SUPPORT_HT40
+struct wsm_tx {
+	/* common WSM header */
+	/* [in/wsm] */ struct wsm_hdr hdr;
+
+	/* Packet identifier that meant to be used in completion. */
+	/* [in] */ __le32 packetID;
+
+	/* WSM_QUEUE_... */
+	/* [in] */ u8 queueId;
+
+	/* True: another packet is pending on the host for transmission. */
+	/* [wsm] */ u8 more;
+
+	/* [in] */ u8 DataOffset;
+
+	/* PTA Priority */
+	/* [in] */ u8 EptaPriority;
+
+	/* [in] */ __le16 TxRateEntry;
+
+	/* Tx Rate Retry Policy */
+	/* [in] */ u8 TxPolicyIndex;
+
+	/* [in] */ u8 ExpireTimeSetting;
+
+	/* [wsm] */ __le32 expireTime;
+
+	/* Should be 0. */
+	/* [in] */ __le32 reserved;
+};
+#else
 struct wsm_tx {
 	/* common WSM header */
 	/* [in/wsm] */ struct wsm_hdr hdr;
@@ -889,6 +1008,7 @@ struct wsm_tx {
 	/* WSM_HT_TX_... */
 	/* [in] */ __le32 htTxParameters;
 };
+#endif
 
 /* = sizeof(generic hi hdr) + sizeof(wsm hdr) + sizeof(alignment) */
 #define WSM_TX_EXTRA_HEADROOM (28)
@@ -901,8 +1021,13 @@ struct wsm_rx {
 	/* Specifies the channel of the received packet. */
 	/* [out] */ u16 channelNumber;
 
+#ifdef SUPPORT_HT40
+	/* [out] */ u16 rxedRateEntry;
+	/* [out] */ u8 Reserved[3];
+#else
 	/* WSM_TRANSMIT_RATE_... */
 	/* [out] */ u8 rxedRate;
+#endif
 
 	/* This value is expressed in signed Q8.0 format for */
 	/* RSSI and unsigned Q7.1 format for RCPI. */
@@ -948,6 +1073,22 @@ struct xradio_wsm_event {
 
 
 /* 3.23 */
+#ifdef SUPPORT_HT40
+struct wsm_join {
+	/* Phy Mode Configuration */
+	/* [in] */ struct phy_mode_cfg PhyModeCfg;
+
+	/* [in] */ u16 channelNumber;
+
+	/* [in] */ u8 bssid[6];
+
+	/* [in] */ u16 atimWindow;
+
+	/* WSM_JOIN_MODE_... */
+	/* [in] */ u8 mode;
+
+	/* [in] */ u8 probeForJoin;
+#else
 struct wsm_join {
 	/* WSM_JOIN_MODE_... */
 	/* [in] */ u8 mode;
@@ -975,6 +1116,7 @@ struct wsm_join {
 	/* Specifies if a probe request should be send with the */
 	/* specified SSID when joining to the network. */
 	/* [in] */ u8 probeForJoin;
+#endif
 
 	/* DTIM Period (In multiples of beacon interval) */
 	/* [in] */ u8 dtimPeriod;
@@ -1220,6 +1362,24 @@ struct wsm_switch_channel {
 int wsm_switch_channel(struct xradio_common *hw_priv,
 		       const struct wsm_switch_channel *arg, int if_id);
 
+#ifdef SUPPORT_HT40
+struct wsm_start {
+	/* [in] */ struct phy_mode_cfg PhyModeCfg;
+
+	/* Channel number */
+	/* [in] */ u16 channelNumber;
+
+	/* [in] */ u32 CTWindow;
+
+	/* [in] */ u32 beaconInterval;
+
+	/* WSM_START_MODE_... */
+	/* [in] */ u8 mode;
+
+	/* [in] */ u8 DTIMPeriod;
+
+	/* [in] */ u8 probeDelay;
+#else
 struct wsm_start {
 	/* WSM_START_MODE_... */
 	/* [in] */ u8 mode;
@@ -1247,6 +1407,7 @@ struct wsm_start {
 	/* The delay time (in microseconds) period */
 	/* before sending a probe-request. */
 	/* [in] */ u8 probeDelay;
+#endif
 
 	/* Length of the SSID */
 	/* [in] */ u8 ssidLength;
@@ -1809,6 +1970,9 @@ static inline int wsm_set_beacon_filter_table(struct xradio_common *hw_priv,
 
 #define WSM_BEACON_FILTER_ENABLE	BIT(0) /* Enable/disable beacon filtering */
 #define WSM_BEACON_FILTER_AUTO_ERP	BIT(1) /* If 1 FW will handle ERP IE changes internally */
+#ifdef SUPPORT_HT40
+#define WSM_BEACON_FILTER_AUTO_HT	BIT(2)
+#endif
 
 struct wsm_beacon_filter_control {
 	int enabled;
@@ -1883,6 +2047,39 @@ static inline int wsm_set_inactivity(struct xradio_common *hw_priv,
 			     sizeof(val), if_id);
 }
 
+#ifdef SUPPORT_HT40
+struct template_frame_hdr {
+	__le16 frame_type;
+	__le16 rate_entry;
+	__le32 frmlen; /* not include itself. */
+} __packed;
+
+struct wsm_template_frame {
+	u16 frame_type;
+	u16 rate;
+	bool disable;
+	struct sk_buff *skb;
+};
+
+static inline int wsm_set_template_frame(struct xradio_common *hw_priv,
+					 struct wsm_template_frame *arg,
+					 int if_id)
+{
+	int ret;
+	struct template_frame_hdr *tmp_hdr =
+		(struct template_frame_hdr *)skb_push(arg->skb, sizeof(*tmp_hdr));
+	tmp_hdr->frame_type = __cpu_to_le16(arg->frame_type);
+	tmp_hdr->rate_entry = __cpu_to_le16(arg->rate);
+	if (arg->disable)
+		tmp_hdr->frmlen = 0;
+	else
+		tmp_hdr->frmlen = __cpu_to_le32(arg->skb->len - sizeof(*tmp_hdr));
+	ret = wsm_write_mib(hw_priv, WSM_MIB_ID_TEMPLATE_FRAME, (void *)tmp_hdr,
+			    arg->skb->len, if_id);
+	skb_pull(arg->skb, sizeof(*tmp_hdr));
+	return ret;
+}
+#else
 struct wsm_template_frame {
 	u8 frame_type;
 	u8 rate;
@@ -1907,6 +2104,7 @@ static inline int wsm_set_template_frame(struct xradio_common *hw_priv,
 	skb_pull(arg->skb, 4);
 	return ret;
 }
+#endif
 
 
 struct wsm_protected_mgmt_policy {
@@ -1951,6 +2149,16 @@ static inline int wsm_set_block_ack_policy(struct xradio_common *hw_priv,
 			     sizeof(val), if_id);
 }
 
+#ifdef SUPPORT_HT40
+struct wsm_association_mode {
+	u8 flags;		/* WSM_ASSOCIATION_MODE_... */
+	u8 reserved0;
+	struct phy_mode_cfg PhyModeCfg;
+	u8 mpduStartSpacing;
+	u8 reserved1[3];
+	__le32 basicRateSet;
+} __packed;
+#else
 struct wsm_association_mode {
 	u8 flags;		/* WSM_ASSOCIATION_MODE_... */
 	u8 preambleType;	/* WSM_JOIN_PREAMBLE_... */
@@ -1958,6 +2166,7 @@ struct wsm_association_mode {
 	u8 mpduStartSpacing;
 	__le32 basicRateSet;
 };
+#endif
 
 static inline int wsm_set_association_mode(struct xradio_common *hw_priv,
 					   struct wsm_association_mode *arg,
@@ -1979,12 +2188,22 @@ struct wsm_set_tx_rate_retry_policy_policy {
 	u8 policyFlags;
 	u8 rateRecoveryCount;
 	u8 reserved[3];
+#ifdef SUPPORT_HT40
+	__le16 rate_entrys[MAX_RATES_STAGE];
+#else
 	__le32 rateCountIndices[3];
+#endif
 } __packed;
 
+#ifdef SUPPORT_HT40
+#define WSM_TX_POLICY_CACHE_SIZE	(16)
+#else
+#define WSM_TX_POLICY_CACHE_SIZE	(8)
+#endif
+
 struct wsm_set_tx_rate_retry_policy {
 	struct wsm_set_tx_rate_retry_policy_header hdr;
-	struct wsm_set_tx_rate_retry_policy_policy tbl[8];
+	struct wsm_set_tx_rate_retry_policy_policy tbl[WSM_TX_POLICY_CACHE_SIZE];
 } __packed;
 
 static inline int wsm_set_tx_rate_retry_policy(struct xradio_common *hw_priv,
@@ -2078,7 +2297,7 @@ struct wsm_group_tx_seq {
 
 /* 4.39 SetHtProtection - WO */
 #define WSM_DUAL_CTS_PROT_ENB		(1 << 0)
-#define WSM_NON_GREENFIELD_STA		PRESENT(1 << 1)
+#define WSM_NON_GREENFIELD_STA		(1 << 1)
 #define WSM_HT_PROT_MODE__NO_PROT	(0 << 2)
 #define WSM_HT_PROT_MODE__NON_MEMBER	(1 << 2)
 #define WSM_HT_PROT_MODE__20_MHZ	(2 << 2)
@@ -2250,11 +2469,18 @@ static inline int wsm_set_uapsd_info(struct xradio_common *hw_priv,
 }
 
 /* 4.22 OverrideInternalTxRate */
+#ifdef SUPPORT_HT40
+struct wsm_override_internal_txrate {
+	__le16 internalTxRateEntry;
+	__le16 nonErpInterTxRateEntry;
+} __packed;
+#else
 struct wsm_override_internal_txrate {
 	u8 internalTxRate;
 	u8 nonErpInternalTxRate;
 	u8 reserved[2];
 } __packed;
+#endif
 
 static inline int
 wsm_set_override_internal_txrate(struct xradio_common *hw_priv,
diff --git a/xradio.h b/xradio.h
index 9506986..8e0f1b8 100644
--- a/xradio.h
+++ b/xradio.h
@@ -39,6 +39,13 @@
 #define IEEE80211_QOS_DATAGRP   0x0080
 #define WSM_KEY_MAX_IDX         20
 
+#ifdef SUPPORT_HT40
+#define MAX_RATES_STAGE   6
+#else
+#define MAX_RATES_STAGE   8
+#endif
+#define MAX_RATES_RETRY   7
+
 #include "queue.h"
 #include "wsm.h"
 #include "scan.h"
@@ -53,6 +60,10 @@ static inline int del_timer_sync(struct timer_list *timer)
 	return timer_delete_sync(timer);
 }
 #endif
+#if (LINUX_VERSION_CODE >= KERNEL_VERSION(6, 16, 0))
+#define from_timer(var, callback_timer, timer_fieldname) \
+	timer_container_of(var, callback_timer, timer_fieldname)
+#endif
 
 /* #define ROC_DEBUG */
 /* hidden ssid is only supported when separate probe resp IE
@@ -96,8 +107,7 @@ static inline int del_timer_sync(struct timer_list *timer)
 #define WSM_MAX_BUF		30
 #endif
 
-#define MAX_RATES_STAGE   8   //
-#define MAX_RATES_RETRY   7
+/* MAX_RATES_STAGE and MAX_RATES_RETRY defined above before wsm.h */
 
 #define XRADIO_WORKQUEUE   "xradio_wq"
 #define WIFI_CONF_PATH    "/data/xr_wifi.conf"
@@ -286,6 +296,10 @@ struct xradio_common {
 	struct ieee80211_low_level_stats stats;
 
 	struct xradio_ht_oper		ht_oper;
+#ifdef SUPPORT_HT40
+	struct phy_mode_cfg		join_phy_mode;
+	bool				join_phy_mode_valid;
+#endif
 	int				tx_burst_idx;
 
 	struct ieee80211_iface_limit		if_limits1[2];
@@ -544,13 +558,15 @@ struct xradio_vif *xrwl_get_activevif(struct xradio_common *hw_priv)
 
 static inline bool is_hardware_xradio(struct xradio_common *hw_priv)
 {
-	return (hw_priv->hw_revision == XR819_HW_REV0);
+	return (hw_priv->hw_revision == XR819_HW_REV0 ||
+		hw_priv->hw_revision == XR829_HW_REV0);
 }
 
 static inline int xrwl_get_nr_hw_ifaces(struct xradio_common *hw_priv)
 {
 	switch(hw_priv->hw_revision) {
 		case XR819_HW_REV0:
+		case XR829_HW_REV0:
 		default:
 			return 1;
 	}
EOF_XR829_PATCH

# Park the non-freezable xradio_bh kthread and request MMC_PM_KEEP_POWER across
# SDIO suspend/resume so s2idle resume does not deadlock in mmc_claim_host().
# Adapted from leow149/trimui-a133-mainline-port patch 0088 (GPL-2.0,
# Signed-off-by: leow149 <leow149@lucidmail.xyz>).
patch --batch -p1 -d "$work" <<'EOF_XR829_SUSPEND_PATCH'
diff --git a/bh.c b/bh.c
index 592fad2..65c4f0e 100644
--- a/bh.c
+++ b/bh.c
@@ -26,13 +26,6 @@
 #define PIGGYBACK_CTRL_REG	(2)
 #define EFFECTIVE_BUF_SIZE	(MAX_SZ_RD_WR_BUFFERS - PIGGYBACK_CTRL_REG)
 
-/* Suspend state privates */
-enum xradio_bh_pm_state {
-	XRADIO_BH_RESUMED = 0,
-	XRADIO_BH_SUSPEND,
-	XRADIO_BH_SUSPENDED,
-	XRADIO_BH_RESUME,
-};
 typedef int (*xradio_wsm_handler)(struct xradio_common *hw_priv, u8 *data, size_t size);
 
 #ifdef MCAST_FWDING
@@ -805,7 +798,16 @@ static int xradio_bh(void *arg)
 			  //}
 			  //continue;
 			  //}
-		} else if (suspend) {
+		} else if (suspend == XRADIO_BH_RESUME) {
+			/*
+			 * Resume requested before this thread parked (the park
+			 * timed out): there is nothing to undo, just report
+			 * that the thread runs, or later parks would be skipped.
+			 */
+			atomic_cmpxchg(&hw_priv->bh_suspend, XRADIO_BH_RESUME,
+				       XRADIO_BH_RESUMED);
+			wake_up(&hw_priv->bh_evt_wq);
+		} else if (suspend == XRADIO_BH_SUSPEND) {
 			dev_dbg(hw_priv->pdev, "Host suspend request.\n");
 			/* Check powersave setting again. */
 			if (hw_priv->powersave_enabled) {
@@ -815,8 +817,14 @@ static int xradio_bh(void *arg)
 				hw_priv->device_can_sleep = true;
 			}
 
-			/* bh thread go to suspend. */
-			atomic_set(&hw_priv->bh_suspend, XRADIO_BH_SUSPENDED);
+			/*
+			 * bh thread go to suspend, unless the request was
+			 * withdrawn meanwhile (the park timed out and resume
+			 * was requested): then handle that on the next loop.
+			 */
+			if (atomic_cmpxchg(&hw_priv->bh_suspend, XRADIO_BH_SUSPEND,
+					   XRADIO_BH_SUSPENDED) != XRADIO_BH_SUSPEND)
+				continue;
 			wake_up(&hw_priv->bh_evt_wq);
 			status = wait_event_interruptible(hw_priv->bh_wq,
 					XRADIO_BH_RESUME == atomic_read(&hw_priv->bh_suspend));
@@ -827,12 +835,16 @@ static int xradio_bh(void *arg)
 				break;
 			}
 			dev_dbg(hw_priv->pdev, "Host resume.\n");
-			atomic_set(&hw_priv->bh_suspend, XRADIO_BH_RESUMED);
+			atomic_cmpxchg(&hw_priv->bh_suspend, XRADIO_BH_RESUME,
+				       XRADIO_BH_RESUMED);
 			wake_up(&hw_priv->bh_evt_wq);
 		}
 	} /* for (;;)*/
 
 	dev_err(hw_priv->pdev, "bh thread exiting\n");
+	/* Nothing services the chip any more: let waiters and suspend know. */
+	hw_priv->bh_error = 1;
+	wake_up(&hw_priv->bh_evt_wq);
 
 	return 0;
 }
diff --git a/bh.h b/bh.h
index ca9187e..c9e016f 100644
--- a/bh.h
+++ b/bh.h
@@ -18,6 +18,14 @@
 
 #define SDIO_BLOCK_SIZE (528)
 
+/* bh thread suspend states (hw_priv->bh_suspend) */
+enum xradio_bh_pm_state {
+	XRADIO_BH_RESUMED = 0,
+	XRADIO_BH_SUSPEND,
+	XRADIO_BH_SUSPENDED,
+	XRADIO_BH_RESUME,
+};
+
 int xradio_register_bh(struct xradio_common *hw_priv);
 void xradio_unregister_bh(struct xradio_common *hw_priv);
 void xradio_irq_handler(struct xradio_common *hw_priv);
diff --git a/sdio.c b/sdio.c
index 47177ae..4313342 100644
--- a/sdio.c
+++ b/sdio.c
@@ -21,6 +21,7 @@
 #include "xradio.h"
 #include "sdio.h"
 #include "main.h"
+#include "bh.h"
 
 /* sdio vendor id and device id*/
 #define SDIO_VENDOR_ID_XRADIO 0x0020
@@ -248,18 +249,60 @@ static void sdio_remove(struct sdio_func *func)
 
 static int sdio_suspend(struct device *dev)
 {
-	int ret = 0;
-	/*
 	struct sdio_func *func = dev_to_sdio_func(dev);
+	struct xradio_common *hw_priv = sdio_get_drvdata(func);
+	int ret;
+
+	/*
+	 * The bh thread is not freezable and polls the chip over SDIO every
+	 * HZ/30. Park it before the MMC card/host suspend, otherwise it ends up
+	 * owning the host across suspend and mmc_sdio_resume() blocks forever
+	 * in mmc_claim_host(). With WoWLAN, mac80211's suspend
+	 * (xradio_wow_suspend()) has parked it already and its resume
+	 * releases it: only undo what we did here.
+	 */
+	/* A resume still being taken over by the bh thread: let it finish. */
+	if (hw_priv && atomic_read(&hw_priv->bh_suspend) == XRADIO_BH_RESUME &&
+	    !wait_event_timeout(hw_priv->bh_evt_wq, hw_priv->bh_error ||
+				atomic_read(&hw_priv->bh_suspend) ==
+				XRADIO_BH_RESUMED, HZ)) {
+		dev_err(dev, "bh thread did not resume, cannot park it\n");
+		return -EBUSY;
+	}
+
+	if (hw_priv && !hw_priv->bh_error &&
+	    atomic_read(&hw_priv->bh_suspend) == XRADIO_BH_RESUMED) {
+		ret = xradio_bh_suspend(hw_priv);
+		if (ret && !hw_priv->bh_error) {
+			dev_err(dev, "bh thread did not park for suspend: %d\n",
+				ret);
+			xradio_bh_resume(hw_priv);
+			return -EBUSY;
+		}
+		hw_priv->bh_parked_by_sdio = !ret;
+	}
+
+	/* Keep the chip (and its firmware) powered across suspend. */
 	ret = sdio_set_host_pm_flags(func, MMC_PM_KEEP_POWER);
-	if (ret)
-		sbus_printk(XRADIO_DBG_ERROR, "set MMC_PM_KEEP_POWER error\n");
-	*/
+	if (ret) {
+		dev_err(dev, "set MMC_PM_KEEP_POWER failed: %d\n", ret);
+		if (hw_priv && hw_priv->bh_parked_by_sdio) {
+			hw_priv->bh_parked_by_sdio = false;
+			xradio_bh_resume(hw_priv);
+		}
+	}
 	return ret;
 }
 
 static int sdio_resume(struct device *dev)
 {
+	struct xradio_common *hw_priv = sdio_get_drvdata(dev_to_sdio_func(dev));
+
+	if (hw_priv && hw_priv->bh_parked_by_sdio) {
+		hw_priv->bh_parked_by_sdio = false;
+		if (xradio_bh_resume(hw_priv))
+			dev_warn(dev, "bh thread did not resume\n");
+	}
 	return 0;
 }
 
diff --git a/xradio.h b/xradio.h
index f04736b..9a3c8ec 100644
--- a/xradio.h
+++ b/xradio.h
@@ -230,6 +230,7 @@ struct xradio_common {
 	atomic_t			bh_tx;
 	atomic_t			bh_term;
 	atomic_t			bh_suspend;
+	bool				bh_parked_by_sdio; /* sdio_suspend() parked bh */
 	struct task_struct		*bh_thread;
 	int				bh_error;
 	wait_queue_head_t		bh_wq;
EOF_XR829_SUSPEND_PATCH

make -s -j"$jobs" M="$work" modules

modules="$root/usr/lib/modules/$release/extra"
mkdir -p "$modules" "$root/usr/share/licenses/xr829"
install -m 0644 "$work/xradio_wlan.ko" "$modules/xradio_wlan.ko"
"${CROSS_COMPILE}strip" --strip-debug "$modules/xradio_wlan.ko"
cp "$work/LICENSE" "$root/usr/share/licenses/xr829/LICENSE"

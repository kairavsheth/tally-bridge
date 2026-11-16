-- Off-market trades and gifts (Corporate Actions → Off-market & gifts): who
-- the shares were bought from / sold to / gifted by / gifted to.
ALTER TABLE trade_groups ADD COLUMN counterparty TEXT;

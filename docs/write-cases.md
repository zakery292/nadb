# Writes compared with MySQL 8.0.45 on 0.1.0

Use the part, seed and round with `compare.js --repeat part/seed/round.step`.
For oneof set `ONEOF=all`. Its numbers below omit the common step suffix
`.1` (the table read after statement `.0`). Each id appears once even
when more than one table differed. A second discrepancy at the same
statement does not count as another independent fault.

## Seed 1234

### oneof (13) already visible in id and o

766 1607 1939 4610 4681 6900 8430 10735 16154 16796 17038 18072 18927

### oneof (537) with an earlier difference

4 10 23 90 96 114 150 200 253 285 352 369 413 443 520 564 578 629 659 667 719 722 816 988 1145
1150 1398 1518 1548 1613 1642 1644 1664 1712 1724 1859 1995 2067 2077 2137 2214 2222 2302 2317
2360 2469 2472 2503 2641 2695 2714 2786 2787 2818 2888 2904 2921 2950 2990 2996 3032 3058 3083
3090 3097 3237 3370 3402 3435 3499 3509 3579 3666 3693 3753 3757 3788 3803 3855 3876 3885 3920
3929 3932 3983 4046 4054 4078 4104 4134 4152 4165 4219 4235 4291 4314 4363 4389 4400 4415 4425
4442 4474 4476 4486 4519 4582 4600 4642 4659 4705 4767 4776 4810 4916 4925 4951 4955 4991 5011
5130 5182 5230 5250 5377 5383 5429 5440 5456 5578 5632 5675 5725 5766 5773 5774 5821 5875 5888
6000 6018 6045 6163 6242 6285 6360 6369 6384 6399 6472 6482 6502 6561 6569 6601 6615 6657 6678
6687 6707 6712 6741 6785 6828 6893 6979 6985 7003 7041 7063 7108 7111 7151 7222 7286 7328 7338
7430 7441 7459 7548 7550 7564 7681 7695 7705 7737 7741 7747 7758 7766 7829 7840 7868 7918 7939
7954 7970 8010 8072 8115 8117 8135 8204 8207 8231 8233 8302 8323 8333 8358 8401 8429 8438 8449
8597 8601 8609 8624 8654 8710 8751 8777 8835 8859 9102 9193 9255 9275 9303 9307 9324 9328 9353
9363 9402 9515 9562 9578 9625 9665 9681 9705 9707 9720 9757 9762 9983 10028 10092 10112 10145
10154 10158 10173 10174 10195 10253 10284 10354 10371 10421 10449 10576 10612 10688 10699
10707 10725 10743 10763 10781 10810 10839 10903 10940 10952 10959 11008 11013 11021 11034
11098 11113 11140 11206 11247 11302 11319 11347 11396 11412 11448 11450 11465 11537 11555
11679 11690 11798 11856 11966 11967 11985 12005 12125 12202 12226 12277 12306 12372 12387
12473 12478 12486 12499 12534 12591 12609 12671 12730 12739 12754 12836 12877 12913 12921
12933 12947 13007 13034 13041 13070 13119 13187 13229 13302 13326 13356 13425 13470 13556
13660 13735 13736 13778 13834 13899 13907 13935 13991 14028 14092 14233 14263 14301 14353
14359 14363 14366 14368 14472 14493 14503 14523 14546 14554 14601 14614 14701 14742 14783
14830 14849 14865 14883 14907 14948 15056 15058 15064 15130 15170 15220 15269 15281 15307
15332 15346 15362 15408 15411 15426 15569 15586 15619 15639 15734 15813 15827 15887 15901
15917 15925 15974 15990 16080 16082 16086 16089 16107 16122 16216 16220 16272 16313 16350
16372 16448 16497 16515 16570 16571 16606 16722 16771 16838 16847 16885 16890 16947 17012
17020 17080 17110 17130 17163 17189 17261 17275 17296 17297 17312 17335 17410 17499 17583
17600 17657 17669 17670 17700 17703 17765 17845 17937 18009 18039 18047 18117 18139 18163
18164 18191 18228 18257 18281 18309 18367 18423 18469 18471 18505 18520 18521 18627 18634
18771 18773 18803 18887 18957 18965 18972 18992 19026 19033 19038 19050 19088 19109 19136
19141 19206 19220 19228 19296 19314 19316 19496 19546 19602 19616 19650 19684 19734 19746
19807 19848 19876 19911 19937 19982 19996 20017 20062 20170 20208 20247 20264 20275 20286
20327 20408 20598 20601 20603 20625 20800 20806 20808 20878 20899 20940 20947 20995 20999

### joinwrites (6) with an earlier difference

4.0 14.3 20.0 22.5 24.1 58.1

## Seed 1235

### oneof (15) already visible in id and o

360 2856 3559 4893 6719 8743 9157 11015 11761 11861 13048 15088 15161 17003 17134

### oneof (553) with an earlier difference

14 38 153 222 314 350 359 375 441 502 545 563 569 621 637 670 707 758 770 809 840 854 882 905
947 1051 1091 1116 1158 1197 1217 1218 1230 1277 1288 1291 1370 1392 1399 1434 1556 1592 1620
1664 1722 1864 1909 1911 1916 1932 2028 2048 2138 2163 2189 2202 2203 2207 2224 2227 2300 2334
2340 2368 2378 2406 2459 2461 2466 2550 2647 2658 2662 2680 2690 2691 2693 2694 2704 2711 2716
2771 2780 2828 2872 2874 2875 2944 2968 3059 3135 3195 3196 3276 3365 3369 3380 3391 3411 3423
3602 3621 3666 3679 3713 3721 3723 3745 3760 3810 3824 3849 3879 3898 3915 3941 3970 4028 4068
4106 4149 4172 4180 4202 4219 4263 4264 4346 4489 4521 4526 4529 4561 4638 4710 4738 4750 4755
4781 4788 4797 4808 4809 4836 4841 4853 4913 4914 4919 5027 5047 5122 5133 5136 5175 5206 5243
5283 5453 5494 5516 5520 5592 5688 5746 5763 5781 5835 5857 5895 5930 5962 6030 6062 6071 6084
6088 6089 6114 6164 6211 6215 6235 6243 6280 6288 6298 6318 6373 6386 6421 6527 6574 6595 6617
6675 6679 6729 6730 6766 6794 6907 7057 7173 7190 7231 7270 7381 7387 7470 7520 7549 7560 7643
7689 7693 7694 7735 7844 7908 8003 8023 8060 8073 8105 8146 8357 8358 8376 8425 8537 8595 8636
8687 8731 8803 8841 8867 8878 8929 8956 8957 9017 9020 9049 9050 9069 9163 9179 9182 9213 9258
9273 9313 9427 9444 9458 9521 9536 9546 9557 9599 9713 9742 9750 9787 9825 9831 9902 9915 9940
10006 10009 10011 10019 10130 10139 10148 10192 10239 10249 10262 10281 10291 10354 10363
10393 10430 10443 10486 10540 10588 10629 10675 10708 10807 10889 10922 10982 10986 11134
11187 11202 11217 11250 11255 11263 11281 11295 11318 11329 11365 11402 11415 11446 11481
11524 11546 11596 11616 11625 11630 11678 11679 11698 11782 11822 11852 11979 12019 12037
12044 12087 12097 12163 12231 12329 12476 12479 12567 12580 12611 12629 12643 12707 12718
12771 12796 12853 12857 12866 12886 12904 12920 12936 12951 12955 12990 13073 13105 13141
13143 13219 13237 13238 13250 13306 13323 13349 13409 13414 13430 13435 13443 13483 13644
13712 13751 13753 13798 13810 13906 13925 14030 14084 14137 14148 14168 14253 14314 14324
14328 14363 14374 14398 14494 14589 14690 14791 14836 14945 14972 15009 15026 15041 15062
15070 15106 15151 15179 15200 15224 15269 15299 15362 15391 15400 15406 15413 15451 15491
15553 15569 15573 15618 15648 15686 15813 15826 15836 15864 15877 15926 15984 15999 16002
16021 16050 16149 16154 16167 16219 16227 16331 16359 16368 16369 16375 16384 16387 16495
16700 16724 16762 16827 17020 17099 17170 17204 17255 17267 17283 17334 17439 17530 17592
17606 17636 17653 17692 17694 17786 17806 17822 17878 17903 17916 17992 18033 18044 18145
18162 18212 18250 18258 18297 18299 18305 18325 18371 18394 18447 18452 18495 18514 18526
18534 18593 18623 18625 18790 18857 18895 18897 18903 18929 18970 19001 19069 19074 19100
19106 19127 19213 19217 19221 19309 19335 19479 19540 19579 19597 19687 19694 19705 19781
19783 19785 19832 19955 19979 20012 20034 20035 20089 20126 20216 20255 20363 20420 20429
20465 20504 20537 20645 20657 20766 20810 20842 20885 20888 20938 20984

### joinwrites (4) with an earlier difference

1.1 9.2 32.2 55.0

### jsondocs (1) with an earlier difference

0.120

## Seed 1236

### oneof (14) already visible in id and o

1107 2222 4589 6072 7593 11061 11630 11811 12091 12706 12817 13393 16963 18773

### oneof (522) with an earlier difference

28 66 139 206 211 276 305 348 489 503 525 554 625 763 778 856 876 895 911 936 1013 1037 1073
1106 1114 1235 1245 1289 1356 1368 1371 1428 1512 1567 1583 1597 1601 1623 1644 1728 1756 1773
1777 1786 1824 1836 1849 1853 1904 1920 1924 1937 1948 1969 1994 2054 2112 2119 2141 2164 2186
2267 2275 2326 2512 2564 2623 2664 2718 2810 2839 2844 2869 2874 2914 2985 3010 3041 3108 3116
3145 3152 3164 3172 3204 3239 3273 3467 3474 3492 3582 3658 3711 3749 3774 3867 3941 4026 4062
4132 4152 4154 4163 4200 4296 4348 4357 4391 4396 4400 4452 4469 4502 4557 4659 4673 4705 4760
4776 4812 4818 4840 4872 4915 4918 4970 5023 5083 5172 5184 5207 5267 5270 5282 5299 5354 5358
5373 5395 5404 5422 5453 5496 5516 5593 5607 5728 5776 5841 5873 5908 5979 5982 6035 6053 6066
6112 6132 6243 6297 6374 6464 6477 6486 6507 6538 6553 6572 6604 6633 6701 6725 6832 6841 6852
7015 7052 7093 7117 7157 7173 7297 7313 7328 7333 7374 7453 7487 7557 7602 7625 7626 7694 7813
7878 7941 7942 7955 8011 8027 8043 8070 8071 8083 8158 8162 8179 8220 8258 8284 8289 8349 8410
8427 8462 8478 8482 8488 8508 8543 8568 8605 8655 8681 8707 8853 8960 9050 9071 9075 9078 9089
9104 9142 9271 9308 9328 9565 9579 9612 9665 9768 9809 9826 9849 9857 9877 9938 9962 9977 9986
10101 10139 10150 10282 10316 10324 10403 10463 10568 10696 10699 10729 10761 10775 10782
10807 10859 10862 10873 10913 10938 10995 11026 11162 11211 11252 11262 11366 11458 11484
11521 11532 11552 11563 11570 11575 11620 11635 11669 11684 11716 11731 11766 11767 11789
11822 12191 12223 12263 12312 12348 12351 12527 12556 12564 12653 12672 12685 12724 12727
12793 12831 12862 12874 12901 12934 13030 13062 13102 13139 13194 13221 13228 13243 13349
13367 13410 13420 13495 13504 13510 13520 13540 13550 13551 13566 13578 13649 13712 13941
13956 13973 14051 14058 14206 14228 14251 14286 14291 14347 14370 14392 14450 14456 14568
14574 14611 14774 14789 14815 14861 14877 14978 15077 15099 15153 15194 15276 15287 15319
15392 15461 15486 15513 15559 15598 15679 15702 15710 15739 15771 15842 15912 15917 15932
15958 15986 15997 16005 16046 16063 16076 16122 16130 16133 16159 16161 16177 16203 16220
16310 16329 16383 16388 16426 16459 16478 16535 16544 16667 16723 16727 16795 16892 16909
17074 17107 17129 17193 17207 17211 17239 17253 17254 17297 17345 17384 17467 17536 17603
17649 17754 17756 17768 17796 17858 17900 17909 17955 17961 17982 17988 18063 18078 18095
18132 18200 18219 18301 18333 18402 18416 18437 18441 18454 18463 18484 18515 18551 18561
18592 18598 18703 18734 18774 18852 18940 18945 18954 19089 19145 19172 19236 19387 19461
19489 19498 19580 19663 19684 19755 19780 19806 19871 19885 19890 19933 19957 19979 19989
20046 20094 20126 20130 20172 20188 20255 20273 20297 20366 20399 20402 20490 20518 20520
20556 20569 20597 20603 20618 20650 20737 20811 20814 20837 20848 20936 20955 20978 20979
20997

### joinwrites (8) with an earlier difference

1.1 8.4 25.0 28.0 34.3 50.5 71.1 75.2

### jsondocs (1) with an earlier difference

7.75

## Initial executions in value-order.js

Each line gives mode, expression, execution and all histories with
a different result. Each applies to all three planned table changes
(`none`, `own`, `other`). The calls precede the changes. `a>b` means
execute first with a, then b. `before 1` and `before 2` identify which
call differed. The values have the names in value-order.js.

```text
loose | 'a' BETWEEN ? AND y | before 1 | date
loose | 'a' BETWEEN y AND ? | before 1 | date
loose | ? BETWEEN 5 AND d | before 1 | date
loose | ? BETWEEN d AND a | before 1 | b1, b15, bday, big, bx, day, empty, neg, one, x
loose | ? BETWEEN n AND d | before 1 | date
loose | ? BETWEEN y AND a | before 1 | bday, date, day
loose | ? BETWEEN y AND d | before 1 | date
loose | CASE WHEN NULLIF(m, ?) IS NULL THEN 1 ELSE 0 END=1 | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero, zero>bad, zero>clock, zero>day, zero>nil, zero>overflow, zero>stamp, zero>zero
loose | CASE WHEN NULLIF(m, ?) IS NULL THEN 1 ELSE 0 END=1 | before 2 | bad>clock, bad>stamp, bad>zero, clock>clock, clock>stamp, clock>zero, day>clock, day>stamp, day>zero, nil>clock, nil>stamp, nil>zero, overflow>clock, overflow>stamp, overflow>zero, stamp>clock, stamp>stamp, stamp>zero, zero>clock, zero>stamp, zero>zero
loose | COALESCE(NULLIF(m, ?),'00:00:00')='00:00:00' | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero
loose | COALESCE(NULLIF(m, ?),'00:00:00')='00:00:00' | before 2 | bad>clock, bad>stamp, clock>clock, clock>stamp, day>clock, day>stamp, nil>clock, nil>stamp, overflow>clock, overflow>stamp, stamp>clock, stamp>stamp, zero>clock, zero>stamp
loose | IF(NULLIF(m, ?) IS NULL,1,0)=1 | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero, zero>bad, zero>clock, zero>day, zero>nil, zero>overflow, zero>stamp, zero>zero
loose | IF(NULLIF(m, ?) IS NULL,1,0)=1 | before 2 | bad>clock, bad>stamp, bad>zero, clock>clock, clock>stamp, clock>zero, day>clock, day>stamp, day>zero, nil>clock, nil>stamp, nil>zero, overflow>clock, overflow>stamp, overflow>zero, stamp>clock, stamp>stamp, stamp>zero, zero>clock, zero>stamp, zero>zero
loose | IFNULL(NULLIF(m, ?),0)=0 | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero
loose | IFNULL(NULLIF(m, ?),0)=0 | before 2 | bad>clock, bad>stamp, clock>clock, clock>stamp, day>clock, day>stamp, nil>clock, nil>stamp, overflow>clock, overflow>stamp, stamp>clock, stamp>stamp, zero>clock, zero>stamp
loose | NOT ('a' BETWEEN ? AND y) | before 1 | b1, b15, bday, big, d15, date, day, i1, nul, one
loose | NOT ('a' BETWEEN y AND ?) | before 1 | date, neg, nul
loose | NOT (5 BETWEEN ? AND d) | before 1 | bday, big, date, day, nul
loose | NOT (5 BETWEEN d AND ?) | before 1 | b1, b15, bx, d15, empty, i1, neg, nul, one, x
loose | NOT (? BETWEEN 'a' AND y) | before 1 | neg
loose | NOT (? BETWEEN 5 AND d) | before 1 | b1, b15, bx, d15, date, empty, i1, neg, one, x
loose | NOT (? BETWEEN a AND d) | before 1 | bday, date, day
loose | NOT (? BETWEEN d AND 5) | before 1 | bday, big, date, day
loose | NOT (? BETWEEN d AND a) | before 1 | b1, b15, bday, big, bx, d15, date, day, empty, i1, neg, one, x
loose | NOT (? BETWEEN d AND f) | before 1 | bday, big, date, day, neg
loose | NOT (? BETWEEN d AND n) | before 1 | bday, big, date, day, neg
loose | NOT (? BETWEEN d AND y) | before 1 | bday, big, date, day, neg
loose | NOT (? BETWEEN f AND 5) | before 1 | bday, big, date, day
loose | NOT (? BETWEEN f AND d) | before 1 | b1, b15, bday, big, bx, d15, date, day, empty, i1, neg, one, x
loose | NOT (? BETWEEN n AND 5) | before 1 | bday, big, date, day
loose | NOT (? BETWEEN n AND d) | before 1 | b1, b15, bday, big, bx, d15, date, day, empty, i1, neg, one, x
loose | NOT (? BETWEEN y AND 5) | before 1 | bday, big, date, day
loose | NOT (? BETWEEN y AND a) | before 1 | bday, big, bx, date, day, empty, neg, x
loose | NOT (? BETWEEN y AND d) | before 1 | b1, b15, bday, big, bx, d15, date, day, empty, i1, neg, one, x
loose | NOT (a BETWEEN ? AND d) | before 1 | b1, b15, bday, big, bx, d15, date, day, empty, i1, neg, nul, one, x
loose | NOT (d BETWEEN 5 AND ?) | before 1 | nul
loose | NOT (d BETWEEN ? AND 5) | before 1 | date, nul
loose | NOT (d BETWEEN ? AND a) | before 1 | b1, b15, bday, big, bx, date, day, empty, neg, one, x
loose | NOT (d BETWEEN ? AND d) | before 1 | date
loose | NOT (d BETWEEN ? AND f) | before 1 | b1, b15, bday, big, d15, date, day, i1, nul, one
loose | NOT (d BETWEEN ? AND n) | before 1 | b1, b15, bday, big, d15, date, day, i1, nul, one
loose | NOT (d BETWEEN ? AND y) | before 1 | b1, b15, bday, big, d15, date, day, i1, nul, one
loose | NOT (d BETWEEN a AND ?) | before 1 | big, bx, d15, i1, nul, x
loose | NOT (d BETWEEN d AND ?) | before 1 | date
loose | NOT (d BETWEEN f AND ?) | before 1 | neg, nul
loose | NOT (d BETWEEN n AND ?) | before 1 | neg
loose | NOT (d BETWEEN y AND ?) | before 1 | neg
loose | NOT (f BETWEEN ? AND d) | before 1 | bday, big, date, day, nul
loose | NOT (f BETWEEN d AND ?) | before 1 | b1, b15, bx, d15, empty, i1, neg, nul, one, x
loose | NOT (n BETWEEN ? AND d) | before 1 | bday, big, date, day
loose | NOT (n BETWEEN d AND ?) | before 1 | b1, b15, bx, d15, empty, i1, neg, nul, one, x
loose | NOT (y BETWEEN ? AND a) | before 1 | b15, bday, big, d15, date, day
loose | NOT (y BETWEEN ? AND d) | before 1 | bday, big, date, day
loose | NOT (y BETWEEN ? AND n) | before 1 | date, nul
loose | NOT (y BETWEEN a AND ?) | before 1 | bday, big, bx, day, empty, neg, nul, x
loose | NOT (y BETWEEN d AND ?) | before 1 | b1, b15, bx, d15, empty, i1, neg, nul, one, x
loose | NOT (y BETWEEN n AND ?) | before 1 | nul
loose | NULLIF(m, ?) IS NULL | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero, zero>bad, zero>clock, zero>day, zero>nil, zero>overflow, zero>stamp, zero>zero
loose | NULLIF(m, ?) IS NULL | before 2 | bad>clock, bad>stamp, bad>zero, clock>clock, clock>stamp, clock>zero, day>clock, day>stamp, day>zero, nil>clock, nil>stamp, nil>zero, overflow>clock, overflow>stamp, overflow>zero, stamp>clock, stamp>stamp, stamp>zero, zero>clock, zero>stamp, zero>zero
loose | d BETWEEN ? AND 5 | before 1 | date
loose | d BETWEEN ? AND a | before 1 | b1, b15, big, bx, empty, neg, one, x
loose | d BETWEEN ? AND d | before 1 | date
loose | d BETWEEN a AND ? | before 1 | big, bx, d15, i1, x
loose | d BETWEEN d AND ? | before 1 | date
loose | n BETWEEN ? AND d | before 1 | date
loose | n IN (?, 5) | before 1 | date
loose | y BETWEEN ? AND d | before 1 | date
loose | y BETWEEN ? AND n | before 1 | date
loose | y BETWEEN a AND ? | before 1 | bday, big, day
loose | y IN (?, 5) | before 1 | date
strict | ? BETWEEN 'a' AND y | before 1 | date
strict | ? BETWEEN d AND a | before 1 | b1, b15, bday, big, bx, day, empty, neg, one, x
strict | ? BETWEEN y AND a | before 1 | date, empty
strict | CASE WHEN NULLIF(m, ?) IS NULL THEN 1 ELSE 0 END=1 | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, day>bad, day>clock, day>day, day>nil, day>overflow, day>stamp, day>zero, overflow>bad, overflow>clock, overflow>day, overflow>nil, overflow>overflow, overflow>stamp, overflow>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero, zero>bad, zero>clock, zero>day, zero>nil, zero>overflow, zero>stamp, zero>zero
strict | CASE WHEN NULLIF(m, ?) IS NULL THEN 1 ELSE 0 END=1 | before 2 | bad>clock, bad>day, bad>overflow, bad>stamp, bad>zero, clock>clock, clock>day, clock>overflow, clock>stamp, clock>zero, day>clock, day>day, day>overflow, day>stamp, day>zero, nil>clock, nil>day, nil>overflow, nil>stamp, nil>zero, overflow>clock, overflow>day, overflow>overflow, overflow>stamp, overflow>zero, stamp>clock, stamp>day, stamp>overflow, stamp>stamp, stamp>zero, zero>clock, zero>day, zero>overflow, zero>stamp, zero>zero
strict | COALESCE(NULLIF(m, ?),'00:00:00')='00:00:00' | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, day>bad, day>clock, day>day, day>nil, day>overflow, day>stamp, day>zero, overflow>bad, overflow>clock, overflow>day, overflow>nil, overflow>overflow, overflow>stamp, overflow>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero
strict | COALESCE(NULLIF(m, ?),'00:00:00')='00:00:00' | before 2 | bad>clock, bad>day, bad>overflow, bad>stamp, clock>clock, clock>day, clock>overflow, clock>stamp, day>clock, day>day, day>overflow, day>stamp, nil>clock, nil>day, nil>overflow, nil>stamp, overflow>clock, overflow>day, overflow>overflow, overflow>stamp, stamp>clock, stamp>day, stamp>overflow, stamp>stamp, zero>clock, zero>day, zero>overflow, zero>stamp
strict | IF(NULLIF(m, ?) IS NULL,1,0)=1 | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, day>bad, day>clock, day>day, day>nil, day>overflow, day>stamp, day>zero, overflow>bad, overflow>clock, overflow>day, overflow>nil, overflow>overflow, overflow>stamp, overflow>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero, zero>bad, zero>clock, zero>day, zero>nil, zero>overflow, zero>stamp, zero>zero
strict | IF(NULLIF(m, ?) IS NULL,1,0)=1 | before 2 | bad>clock, bad>day, bad>overflow, bad>stamp, bad>zero, clock>clock, clock>day, clock>overflow, clock>stamp, clock>zero, day>clock, day>day, day>overflow, day>stamp, day>zero, nil>clock, nil>day, nil>overflow, nil>stamp, nil>zero, overflow>clock, overflow>day, overflow>overflow, overflow>stamp, overflow>zero, stamp>clock, stamp>day, stamp>overflow, stamp>stamp, stamp>zero, zero>clock, zero>day, zero>overflow, zero>stamp, zero>zero
strict | IFNULL(NULLIF(m, ?),0)=0 | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, day>bad, day>clock, day>day, day>nil, day>overflow, day>stamp, day>zero, overflow>bad, overflow>clock, overflow>day, overflow>nil, overflow>overflow, overflow>stamp, overflow>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero
strict | IFNULL(NULLIF(m, ?),0)=0 | before 2 | bad>clock, bad>day, bad>overflow, bad>stamp, clock>clock, clock>day, clock>overflow, clock>stamp, day>clock, day>day, day>overflow, day>stamp, nil>clock, nil>day, nil>overflow, nil>stamp, overflow>clock, overflow>day, overflow>overflow, overflow>stamp, stamp>clock, stamp>day, stamp>overflow, stamp>stamp, zero>clock, zero>day, zero>overflow, zero>stamp
strict | NOT (? BETWEEN 'a' AND y) | before 1 | date
strict | NOT (? BETWEEN d AND a) | before 1 | b1, b15, bday, big, bx, day, empty, neg, one, x
strict | NOT (? BETWEEN f AND 5) | before 1 | big, date
strict | NOT (? BETWEEN n AND 5) | before 1 | big, date
strict | NOT (? BETWEEN y AND 5) | before 1 | big, date
strict | NOT (? BETWEEN y AND a) | before 1 | big, date, empty, neg
strict | NOT (m >= ?) | before 1 | bday, day
strict | NOT (y BETWEEN ? AND a) | before 1 | b15, big, d15, date, empty
strict | NOT (y BETWEEN ? AND n) | before 1 | date, nul
strict | NOT (y BETWEEN a AND ?) | before 1 | big, empty, neg, nul
strict | NOT (y BETWEEN n AND ?) | before 1 | nul
strict | NULLIF(m, ?) IS NULL | before 1 | clock>bad, clock>clock, clock>day, clock>nil, clock>overflow, clock>stamp, clock>zero, day>bad, day>clock, day>day, day>nil, day>overflow, day>stamp, day>zero, overflow>bad, overflow>clock, overflow>day, overflow>nil, overflow>overflow, overflow>stamp, overflow>zero, stamp>bad, stamp>clock, stamp>day, stamp>nil, stamp>overflow, stamp>stamp, stamp>zero, zero>bad, zero>clock, zero>day, zero>nil, zero>overflow, zero>stamp, zero>zero
strict | NULLIF(m, ?) IS NULL | before 2 | bad>clock, bad>day, bad>overflow, bad>stamp, bad>zero, clock>clock, clock>day, clock>overflow, clock>stamp, clock>zero, day>clock, day>day, day>overflow, day>stamp, day>zero, nil>clock, nil>day, nil>overflow, nil>stamp, nil>zero, overflow>clock, overflow>day, overflow>overflow, overflow>stamp, overflow>zero, stamp>clock, stamp>day, stamp>overflow, stamp>stamp, stamp>zero, zero>clock, zero>day, zero>overflow, zero>stamp, zero>zero
strict | m < ? | before 1 | bday, day
strict | m = ? | before 1 | bday, day
strict | n IN (?, 5) | before 1 | date
strict | y BETWEEN ? AND a | before 1 | empty
strict | y BETWEEN ? AND n | before 1 | date
strict | y BETWEEN a AND ? | before 1 | big, empty
strict | y IN (?, 5) | before 1 | date
```

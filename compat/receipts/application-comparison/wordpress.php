<?php
define('ABSPATH',realpath($argv[1]).'/');
define('WP_INSTALLING',true);
define('WP_USE_THEMES',false);
define('DISABLE_WP_CRON',true);
define('WP_HTTP_BLOCK_EXTERNAL',true);
define('DB_HOST','127.0.0.1:29306');
define('DB_USER','root');define('DB_PASSWORD','');define('DB_CHARSET','utf8mb4');define('DB_COLLATE','');
define('DB_NAME','capturewp_'.getmypid());
$m=new mysqli('127.0.0.1','root','','',29306);
$m->query('CREATE DATABASE '.DB_NAME.' CHARACTER SET utf8mb4');
$table_prefix='wp_';
$_SERVER['HTTP_HOST']='example.test'; $_SERVER['SERVER_PROTOCOL']='HTTP/1.1';$_SERVER['REQUEST_URI']='/';
require ABSPATH.'wp-settings.php';
require_once ABSPATH.'wp-admin/includes/upgrade.php';
make_db_current_silent();
$setup=[];
foreach ($m->query('SHOW TABLES FROM '.DB_NAME) as $t) {
 $name=array_values($t)[0];
 $setup[]=$m->query('SHOW CREATE TABLE '.DB_NAME.'.'.$name)->fetch_row()[1];
}
$mode=$wpdb->get_var("SELECT @@sql_mode");
$trace=[];$phase='options';
add_filter('query',function($sql)use(&$trace,&$phase){$trace[]=[$phase,$sql];return $sql;},PHP_INT_MAX);
foreach(['siteurl'=>'https://example.test','home'=>'https://example.test','blogname'=>"Shop's journal",'blogdescription'=>'News','posts_per_page'=>10,'timezone_string'=>'UTC','default_category'=>1] as $key=>$value)add_option($key,$value);
update_option('blogdescription','Field notes');delete_option('blogdescription');
$phase='taxonomy';$cat=wp_insert_term('Field notes','category');$cat2=wp_insert_term('News','category');
if(is_wp_error($cat))die($cat->get_error_message());
$ids=[];
foreach(['First sensor','Outdoor sensor','Weekly notes','Spare sensor'] as $i=>$name){
 $phase='post';$id=wp_insert_post(['post_type'=>'post','post_status'=>$i===3?'draft':'publish','post_title'=>$name,'post_content'=>"A site's temperature, № ".($i+1),'post_date'=>'2025-02-0'.($i+1).' 12:00:00','post_category'=>[$i%2?$cat2['term_id']:$cat['term_id']]],true);
 if(is_wp_error($id))die($id->get_error_message());
 $ids[]=$id;$phase='metadata';add_post_meta($id,'reading',10+$i);add_post_meta($id,'station','North');update_post_meta($id,'reading',20+$i);
}
$phase='search';
foreach([['s'=>'sensor'],['cat'=>$cat['term_id']],['meta_query'=>[['key'=>'reading','value'=>21,'compare'=>'>=','type'=>'NUMERIC']]],['post__in'=>[$ids[2],$ids[0]]],['paged'=>2]] as $opts){
 $q=new WP_Query($opts+['posts_per_page'=>2,'post_status'=>'publish','orderby'=>'ID','order'=>'ASC','cache_results'=>false]);
}
$phase='comments';$comment=wp_insert_comment(['comment_post_ID'=>$ids[0],'comment_author'=>'Example','comment_content'=>'Good','comment_approved'=>1,'comment_date'=>'2025-02-02 12:00:00']);
get_comments(['post_id'=>$ids[0],'status'=>'approve']);wp_delete_comment($comment,true);
$phase='cleanup';delete_post_meta($ids[1],'station');wp_delete_post($ids[3],true);
file_put_contents('wordpress.json',json_encode(compact('setup','mode','trace'),JSON_PRETTY_PRINT|JSON_THROW_ON_ERROR));
echo count($setup).' tables '.count($trace)." statements\n";

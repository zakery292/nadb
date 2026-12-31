<?php
$root=realpath($argv[1]).'/upload/';
require $root.'system/helper/utf8.php';
define('DB_PREFIX','oc_');
$mode='NO_ZERO_IN_DATE,NO_ENGINE_SUBSTITUTION';
$m=new mysqli('127.0.0.1','root','','',29306);$db='captureoc_'.getmypid();$m->query("CREATE DATABASE $db");$m->select_db($db);$m->set_charset('utf8mb4');$m->query("SET sql_mode=''");
$setup=[];$trace=[];
$tables=explode(' ','address country zone customer customer_wishlist customer_reward product product_description product_to_store product_discount product_special product_reward stock_status weight_class_description length_class_description review product_to_category category category_description category_to_store category_path manufacturer manufacturer_to_store product_image product_related');
$sql=file_get_contents($root.'install/opencart.sql');
foreach($tables as $t){
 if(!preg_match('/^CREATE TABLE `oc_'.$t.'` .*?;$/ms',$sql,$matches))throw new Exception($t);
 $setup[]=$matches[0];$m->query($matches[0]);
 if(in_array($t,['country','zone','customer']))continue;
 preg_match_all('/^INSERT INTO `oc_'.$t.'` .*?;$/ms',$sql,$ins);
 foreach($ins[0] as $stmt){$setup[]=$stmt;$m->query($stmt);}
}
$m->query("SET sql_mode='$mode'");
class Model {
 public $db,$customer,$config;
 function __construct(){$this->db=$this->customer=$this->config=$this;}
 function getId(){global $customer;return $customer;}
 function get($k){return $k==='config_store_id'?0:1;}
 function query($s){global $m,$phase,$trace;$trace[]=[$phase,$s];$r=$m->query($s);$rows=is_object($r)?$r->fetch_all(MYSQLI_ASSOC):[];return (object)['rows'=>$rows,'row'=>$rows[0]??[],'num_rows'=>count($rows)];}
 function escape($s){global $m;return $m->real_escape_string($s);}
 function getLastId(){global $m;return $m->insert_id;}
}
foreach(['catalog/category','catalog/product','catalog/manufacturer','catalog/review','account/wishlist','account/address'] as $path)require $root.'catalog/model/'.$path.'.php';
$phase='category';$c=new ModelCatalogCategory();foreach([0,20,18,25,9999] as $i){$c->getCategory($i);$c->getCategories($i);}
$phase='brands';$b=new ModelCatalogManufacturer();$b->getManufacturers(['start'=>0,'sort'=>'name','limit'=>4]);$b->getManufacturer(8);
$phase='catalog';$p=new ModelCatalogProduct();$r=new ModelCatalogReview();
foreach([28,29,40,42,9999] as $i){$p->getProduct($i);$p->getCategories($i);$p->getProductImages($i);$p->getProductDiscounts($i);$r->getTotalReviewsByProductId($i);$r->getReviewsByProductId($i);$p->updateViewed($i);}
$phase='search';foreach([['filter_name'=>'Mac'],['filter_category_id'=>20],['filter_manufacturer_id'=>8],['filter_name'=>'zzzz'],['sort'=>'p.price','order'=>'DESC']] as $filter){
 $p->getProducts($filter+['start'=>0,'limit'=>4]);$p->getTotalProducts($filter);
}
$phase='wishlist';$w=new ModelAccountWishlist();
foreach([11,22] as $customer){foreach([28,40,28,42] as $id)$w->addWishlist($id);$w->getWishlist();$w->getTotalWishlist();}
$customer=11;$w->deleteWishlist(40);$w->deleteWishlist(9999);$w->getWishlist();$customer=22;$w->getWishlist();
$phase='address';$a=new ModelAccountAddress();
$data=['firstname'=>'Ana','lastname'=>"O'Neil",'company'=>'','address_1'=>'5 Test Street','address_2'=>'','postcode'=>'101','city'=>'Dublin','country_id'=>1,'zone_id'=>1];$customer=11;
$id=$a->addAddress(11,$data);$id2=$a->addAddress(22,$data);$a->getAddress($id);$a->getTotalAddresses();$data['city']='Cork';$a->editAddress($id,$data);$a->editAddress($id2,$data);$a->deleteAddress($id2);$a->deleteAddress($id);$customer=22;$a->getAddress($id2);$a->getTotalAddresses();
file_put_contents('opencart.json',json_encode(compact('setup','mode','trace'),JSON_PRETTY_PRINT|JSON_THROW_ON_ERROR));echo count($trace)." statements\n";

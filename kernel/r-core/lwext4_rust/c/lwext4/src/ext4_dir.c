/*
 * Copyright (c) 2013 Grzegorz Kostka (kostka.grzegorz@gmail.com)
 *
 *
 * HelenOS:
 * Copyright (c) 2012 Martin Sucha
 * Copyright (c) 2012 Frantisek Princ
 * All rights reserved.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions
 * are met:
 *
 * - Redistributions of source code must retain the above copyright
 *   notice, this list of conditions and the following disclaimer.
 * - Redistributions in binary form must reproduce the above copyright
 *   notice, this list of conditions and the following disclaimer in the
 *   documentation and/or other materials provided with the distribution.
 * - The name of the author may not be used to endorse or promote products
 *   derived from this software without specific prior written permission.
 *
 * THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS OR
 * IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
 * OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED.
 * IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY DIRECT, INDIRECT,
 * INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT
 * NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
 * DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
 * THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
 * (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF
 * THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
 */

/** @addtogroup lwext4
 * @{
 */
/**
 * @file  ext4_dir.h
 * @brief Directory handle procedures.
 */

#include <ext4_config.h>
#include <ext4_types.h>
#include <ext4_misc.h>
#include <ext4_errno.h>
#include <ext4_debug.h>

#include <ext4_trans.h>
#include <ext4_dir.h>
#include <ext4_dir_idx.h>
#include <ext4_crc32.h>
#include <ext4_inode.h>
#include <ext4_fs.h>

#include <string.h>

/****************************************************************************/

/* Walk through a dirent block to find a checksum "dirent" at the tail */
static struct ext4_dir_entry_tail *
ext4_dir_get_tail(struct ext4_inode_ref *inode_ref,
		struct ext4_dir_en *de)
{
	struct ext4_dir_entry_tail *t;
	struct ext4_sblock *sb = &inode_ref->fs->sb;

	t = EXT4_DIRENT_TAIL(de, ext4_sb_get_block_size(sb));

	if (t->reserved_zero1 || t->reserved_zero2)
		return NULL;
	if (to_le16(t->rec_len) != sizeof(struct ext4_dir_entry_tail))
		return NULL;
	if (t->reserved_ft != EXT4_DIRENTRY_DIR_CSUM)
		return NULL;

	return t;
}

#if CONFIG_META_CSUM_ENABLE
static uint32_t ext4_dir_csum(struct ext4_inode_ref *inode_ref,
			      struct ext4_dir_en *dirent, int size)
{
	uint32_t csum;
	struct ext4_sblock *sb = &inode_ref->fs->sb;
	uint32_t ino_index = to_le32(inode_ref->index);
	uint32_t ino_gen = to_le32(ext4_inode_get_generation(inode_ref->inode));

	/* First calculate crc32 checksum against fs uuid */
	csum = ext4_crc32c(EXT4_CRC32_INIT, sb->uuid, sizeof(sb->uuid));
	/* Then calculate crc32 checksum against inode number
	 * and inode generation */
	csum = ext4_crc32c(csum, &ino_index, sizeof(ino_index));
	csum = ext4_crc32c(csum, &ino_gen, sizeof(ino_gen));
	/* Finally calculate crc32 checksum against directory entries */
	csum = ext4_crc32c(csum, dirent, size);
	return csum;
}
#else
#define ext4_dir_csum(...) 0
#endif

bool ext4_dir_csum_verify(struct ext4_inode_ref *inode_ref,
			      struct ext4_dir_en *dirent)
{
#ifdef CONFIG_META_CSUM_ENABLE
	struct ext4_dir_entry_tail *t;
	struct ext4_sblock *sb = &inode_ref->fs->sb;

	/* Compute the checksum only if the filesystem supports it */
	if (ext4_sb_feature_ro_com(sb, EXT4_FRO_COM_METADATA_CSUM)) {
		t = ext4_dir_get_tail(inode_ref, dirent);
		if (!t) {
			/* There is no space to hold the checksum */
			return false;
		}

		ptrdiff_t __unused diff = (char *)t - (char *)dirent;
		uint32_t csum = ext4_dir_csum(inode_ref, dirent, diff);
		if (t->checksum != to_le32(csum))
			return false;

	}
#endif
	return true;
}

void ext4_dir_init_entry_tail(struct ext4_dir_entry_tail *t)
{
	memset(t, 0, sizeof(struct ext4_dir_entry_tail));
	t->rec_len = to_le16(sizeof(struct ext4_dir_entry_tail));
	t->reserved_ft = EXT4_DIRENTRY_DIR_CSUM;
}

void ext4_dir_set_csum(struct ext4_inode_ref *inode_ref,
			   struct ext4_dir_en *dirent)
{
	struct ext4_dir_entry_tail *t;
	struct ext4_sblock *sb = &inode_ref->fs->sb;

	/* Compute the checksum only if the filesystem supports it */
	if (ext4_sb_feature_ro_com(sb, EXT4_FRO_COM_METADATA_CSUM)) {
		t = ext4_dir_get_tail(inode_ref, dirent);
		if (!t) {
			/* There is no space to hold the checksum */
			return;
		}

		ptrdiff_t __unused diff = (char *)t - (char *)dirent;
		uint32_t csum = ext4_dir_csum(inode_ref, dirent, diff);
		t->checksum = to_le32(csum);
	}
}

/**@brief Do some checks before returning iterator.
 * @param it Iterator to be checked
 * @param block_size Size of data block
 * @return Error code
 */
static int ext4_dir_iterator_set(struct ext4_dir_iter *it,
				 uint32_t block_size)
{
	uint32_t off_in_block = it->curr_off % block_size;
	struct ext4_sblock *sb = &it->inode_ref->fs->sb;

	it->curr = NULL;

	/* Ensure proper alignment */
	if ((off_in_block % 4) != 0)
		return EIO;

	/* Ensure that the core of the entry does not overflow the block */
	if (off_in_block > block_size - 8)
		return EIO;

	struct ext4_dir_en *en;
	en = (void *)(it->curr_blk.data + off_in_block);

	/* Stock lwext4 checks. Last leaf dirent has rec_len = rest of
	 * block, so off + length == block_size is valid, not EIO.
	 */
	uint16_t length = ext4_dir_en_get_entry_len(en);
	if (off_in_block + length > block_size)
		return EIO;

	if (ext4_dir_en_get_name_len(sb, en) > length - 8)
		return EIO;

	/* Everything OK - "publish" the entry */
	it->curr = en;
	return EOK;
}

static bool ext4_dir_iter_is_indexed(struct ext4_inode_ref *inode_ref)
{
	return ext4_sb_feature_com(&inode_ref->fs->sb, EXT4_FCOM_DIR_INDEX) &&
	       ext4_inode_has_flag(inode_ref->inode, EXT4_INODE_FLAG_INDEX);
}

static uint16_t ext4_dir_dx_max_limit(struct ext4_sblock *sb, uint32_t hdr)
{
	uint32_t usable = ext4_sb_get_block_size(sb) - hdr;

	if (ext4_sb_feature_ro_com(sb, EXT4_FRO_COM_METADATA_CSUM))
		usable -= sizeof(struct ext4_dir_idx_tail);
	return (uint16_t)(usable / sizeof(struct ext4_dir_idx_entry));
}

static bool ext4_dir_dx_climit_valid(uint16_t count, uint16_t limit,
				     uint16_t max_limit)
{
	if (limit == 0 || limit > max_limit)
		return false;
	if (count == 0 || count > limit)
		return false;
	/* Linux writes limit == capacity. Random leaf inodes almost never match. */
	if (limit + 2 < max_limit)
		return false;
	return true;
}

/** Interior htree node. Empty / deleted-first leaves must not match. */
static bool ext4_dir_block_is_dx_node(struct ext4_sblock *sb, uint8_t *data)
{
	struct ext4_dir_en *en = (void *)data;
	struct ext4_dir_idx_climit *climit;
	uint32_t block_size = ext4_sb_get_block_size(sb);
	uint16_t rec_len, count, limit, max_limit;

	if (ext4_dir_en_get_inode(en) != 0)
		return false;
	if (ext4_dir_en_get_name_len(sb, en) != 0)
		return false;

	rec_len = ext4_dir_en_get_entry_len(en);
	if (rec_len != 8 && rec_len != block_size)
		return false;

	climit = (void *)(data + sizeof(struct ext4_fake_dir_entry));
	count = to_le16(climit->count);
	limit = to_le16(climit->limit);
	max_limit = ext4_dir_dx_max_limit(sb, sizeof(struct ext4_fake_dir_entry));
	if (!ext4_dir_dx_climit_valid(count, limit, max_limit))
		return false;

	/* Leftmost hash is 0. A real leaf's next dirent almost never looks like that. */
	if (count >= 2) {
		struct ext4_dir_idx_entry *first =
			(void *)(data + sizeof(struct ext4_fake_dir_entry) +
				 sizeof(struct ext4_dir_idx_entry));
		if (to_le32(first->hash) != 0)
			return false;
	}
	return true;
}

/** HTree root (block 0): "." / ".." each rec_len=12, then dx_root_info. */
static bool ext4_dir_block_is_dx_root(struct ext4_sblock *sb, uint8_t *data)
{
	struct ext4_dir_en *dot = (void *)data;
	struct ext4_dir_en *dotdot;
	struct ext4_dir_idx_rinfo *info;
	struct ext4_dir_idx_climit *cl;
	uint16_t count, limit, max_limit;

	if (ext4_dir_en_get_inode(dot) == 0)
		return false;
	if (ext4_dir_en_get_name_len(sb, dot) != 1 || dot->name[0] != '.')
		return false;
	if (ext4_dir_en_get_entry_len(dot) != 12)
		return false;

	dotdot = (void *)(data + 12);
	if (ext4_dir_en_get_inode(dotdot) == 0)
		return false;
	if (ext4_dir_en_get_name_len(sb, dotdot) != 2)
		return false;
	if (dotdot->name[0] != '.' || dotdot->name[1] != '.')
		return false;
	if (ext4_dir_en_get_entry_len(dotdot) != 12)
		return false;

	info = (void *)(data + 24);
	if (to_le32(info->reserved_zero) != 0)
		return false;
	if (info->info_length < 8 || info->info_length > 32)
		return false;
	if (info->hash_version > 6)
		return false;
	if (info->indirect_levels > 2)
		return false;

	cl = (void *)(data + 24 + info->info_length);
	count = to_le16(cl->count);
	limit = to_le16(cl->limit);
	max_limit = ext4_dir_dx_max_limit(sb, 24 + info->info_length);
	if (!ext4_dir_dx_climit_valid(count, limit, max_limit))
		return false;
	return true;
}

/** Logical block 0 of an INDEX dir is the htree root (Linux).
 *  Also treat a block that *looks* like a dx root as root if the flag is
 *  missing, so the hash table is never scanned as dirents.
 */
static bool ext4_dir_iblock_is_htree_root(struct ext4_sblock *sb, uint32_t iblock,
					  uint8_t *data, bool indexed)
{
	if (iblock != 0)
		return false;
	if (indexed)
		return true;
	return ext4_dir_block_is_dx_root(sb, data);
}

static int ext4_dir_find_in_dx_root(struct ext4_block *block,
				    struct ext4_sblock *sb, size_t name_len,
				    const char *name,
				    struct ext4_dir_en **res_entry)
{
	struct ext4_dir_en *dot = (void *)block->data;
	struct ext4_dir_en *dotdot = (void *)(block->data + 12);

	(void)sb;
	if (name_len == 1 && name[0] == '.' &&
	    ext4_dir_en_get_inode(dot) != 0) {
		*res_entry = dot;
		return EOK;
	}
	if (name_len == 2 && name[0] == '.' && name[1] == '.' &&
	    ext4_dir_en_get_inode(dotdot) != 0) {
		*res_entry = dotdot;
		return EOK;
	}
	return ENOENT;
}

/**@brief Seek to next valid directory entry.
 *        Here can be jumped to the next data block.
 * @param it  Initialized iterator
 * @param pos Position of the next entry
 * @return Error code
 */
static int ext4_dir_iterator_seek(struct ext4_dir_iter *it, uint64_t pos)
{
	struct ext4_sblock *sb = &it->inode_ref->fs->sb;
	struct ext4_inode *inode = it->inode_ref->inode;
	struct ext4_blockdev *bdev = it->inode_ref->fs->bdev;
	uint64_t size = ext4_inode_get_size(sb, inode);
	uint32_t block_size = ext4_sb_get_block_size(sb);
	bool indexed = ext4_dir_iter_is_indexed(it->inode_ref);
	int r;

	while (1) {
		/* The iterator is not valid until we seek to the desired position */
		it->curr = NULL;

		/* Are we at the end? */
		if (pos >= size) {
			if (it->curr_blk.lb_id) {
				r = ext4_block_set(bdev, &it->curr_blk);
				it->curr_blk.lb_id = 0;
				if (r != EOK)
					return r;
			}

			it->curr_off = pos;
			return EOK;
		}

		/* Compute next block address */
		uint64_t current_blk_idx = it->curr_off / block_size;
		uint32_t next_blk_idx = (uint32_t)(pos / block_size);

		/*
		 * If we don't have a block or are moving across block boundary,
		 * we need to get another block
		 */
		if ((it->curr_blk.lb_id == 0) ||
		    (current_blk_idx != next_blk_idx)) {
			if (it->curr_blk.lb_id) {
				r = ext4_block_set(bdev, &it->curr_blk);
				it->curr_blk.lb_id = 0;

				if (r != EOK)
					return r;
			}

			ext4_fsblk_t next_blk;
			r = ext4_fs_get_inode_dblk_idx(it->inode_ref, next_blk_idx,
						       &next_blk, false);
			if (r != EOK || next_blk == 0) {
				/* Hole / unmapped: do not abort the rest of the dir. */
				pos = ((uint64_t)next_blk_idx + 1) * block_size;
				continue;
			}

			r = ext4_trans_block_get(bdev, &it->curr_blk, next_blk);
			if (r != EOK) {
				it->curr_blk.lb_id = 0;
				pos = ((uint64_t)next_blk_idx + 1) * block_size;
				continue;
			}
		}

		/* HTree root: only "." (offset 0) and ".." (offset 12) are dirents. */
		if (ext4_dir_iblock_is_htree_root(sb, next_blk_idx,
						  it->curr_blk.data, indexed) &&
		    pos != 0 && pos != 12) {
			pos = block_size;
			continue;
		}

		/* Interior htree node: hash table, no names. */
		if (indexed && next_blk_idx != 0 &&
		    (pos % block_size) == 0 &&
		    ext4_dir_block_is_dx_node(sb, it->curr_blk.data)) {
			pos += block_size;
			continue;
		}

		it->curr_off = pos;
		return ext4_dir_iterator_set(it, block_size);
	}
}

int ext4_dir_iterator_init(struct ext4_dir_iter *it,
			   struct ext4_inode_ref *inode_ref, uint64_t pos)
{
	it->inode_ref = inode_ref;
	it->curr = 0;
	it->curr_off = 0;
	it->curr_blk.lb_id = 0;

	return ext4_dir_iterator_seek(it, pos);
}

int ext4_dir_iterator_next(struct ext4_dir_iter *it)
{
	int r = EOK;
	uint16_t skip;

	while (r == EOK) {
		skip = ext4_dir_en_get_entry_len(it->curr);
		r = ext4_dir_iterator_seek(it, it->curr_off + skip);

		if (!it->curr)
			break;
		/*Skip NULL referenced entry*/
		if (ext4_dir_en_get_inode(it->curr) != 0)
			break;
	}

	return r;
}

int ext4_dir_iterator_fini(struct ext4_dir_iter *it)
{
	it->curr = 0;

	if (it->curr_blk.lb_id)
		return ext4_block_set(it->inode_ref->fs->bdev, &it->curr_blk);

	return EOK;
}

void ext4_dir_write_entry(struct ext4_sblock *sb, struct ext4_dir_en *en,
			  uint16_t entry_len, struct ext4_inode_ref *child,
			  const char *name, size_t name_len)
{
	/* Check maximum entry length */
	ext4_assert(entry_len <= ext4_sb_get_block_size(sb));

	/* Set type of entry */
	switch (ext4_inode_type(sb, child->inode)) {
	case EXT4_INODE_MODE_DIRECTORY:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_DIR);
		break;
	case EXT4_INODE_MODE_FILE:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_REG_FILE);
		break;
	case EXT4_INODE_MODE_SOFTLINK:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_SYMLINK);
		break;
	case EXT4_INODE_MODE_CHARDEV:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_CHRDEV);
		break;
	case EXT4_INODE_MODE_BLOCKDEV:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_BLKDEV);
		break;
	case EXT4_INODE_MODE_FIFO:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_FIFO);
		break;
	case EXT4_INODE_MODE_SOCKET:
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_SOCK);
		break;
	default:
		/* FIXME: unsupported filetype */
		ext4_dir_en_set_inode_type(sb, en, EXT4_DE_UNKNOWN);
	}

	/* Set basic attributes */
	ext4_dir_en_set_inode(en, child->index);
	ext4_dir_en_set_entry_len(en, entry_len);
	ext4_dir_en_set_name_len(sb, en, (uint16_t)name_len);

	/* Write name */
	memcpy(en->name, name, name_len);
}

int ext4_dir_add_entry(struct ext4_inode_ref *parent, const char *name,
		       uint32_t name_len, struct ext4_inode_ref *child)
{
	int r;
	struct ext4_fs *fs = parent->fs;
	struct ext4_sblock *sb = &parent->fs->sb;
	bool indexed = ext4_dir_iter_is_indexed(parent);

	/* Linear insert. Do not clear INDEX: iterator still needs it to
	 * skip htree nodes. Do not write into those nodes either —
	 * try_insert would treat the hash table as dirents and smash the tree.
	 */
	uint32_t iblock = 0;
	ext4_fsblk_t fblock = 0;
	uint32_t block_size = ext4_sb_get_block_size(sb);
	uint64_t inode_size = ext4_inode_get_size(sb, parent->inode);
	uint32_t total_blocks = (uint32_t)(inode_size / block_size);

	/* Find a leaf with space. Indexed block 0 is always the hash root —
	 * never insert there, even if the root probe is conservative.
	 */
	bool success = false;
	for (iblock = 0; iblock < total_blocks; ++iblock) {
		if (indexed && iblock == 0)
			continue;

		r = ext4_fs_get_inode_dblk_idx(parent, iblock, &fblock, false);
		if (r != EOK || fblock == 0)
			continue;

		struct ext4_block block;
		r = ext4_trans_block_get(fs->bdev, &block, fblock);
		if (r != EOK)
			return r;

		if (indexed && ext4_dir_block_is_dx_node(sb, block.data)) {
			r = ext4_block_set(fs->bdev, &block);
			if (r != EOK)
				return r;
			continue;
		}

		if (!ext4_dir_csum_verify(parent, (void *)block.data)) {
			ext4_dbg(DEBUG_DIR,
				 DBG_WARN "Leaf block checksum failed."
				 "Inode: %" PRIu32", "
				 "Block: %" PRIu32"\n",
				 parent->index,
				 iblock);
		}

		/* If adding is successful, function can finish */
		r = ext4_dir_try_insert_entry(sb, parent, &block, child,
						name, name_len);
		if (r == EOK)
			success = true;

		r = ext4_block_set(fs->bdev, &block);
		if (r != EOK)
			return r;

		if (success)
			return EOK;
	}

	/* No free block found - needed to allocate next data block */

	iblock = 0;
	fblock = 0;
	r = ext4_fs_append_inode_dblk(parent, &fblock, &iblock);
	if (r != EOK)
		return r;

	/* Load new block */
	struct ext4_block b;

	r = ext4_trans_block_get_noread(fs->bdev, &b, fblock);
	if (r != EOK)
		return r;

	/* Fill block with zeroes */
	memset(b.data, 0, block_size);
	struct ext4_dir_en *blk_en = (void *)b.data;

	/* Save new block */
	if (ext4_sb_feature_ro_com(sb, EXT4_FRO_COM_METADATA_CSUM)) {
		uint16_t el = block_size - sizeof(struct ext4_dir_entry_tail);
		ext4_dir_write_entry(sb, blk_en, el, child, name, name_len);
		ext4_dir_init_entry_tail(EXT4_DIRENT_TAIL(b.data, block_size));
	} else {
		ext4_dir_write_entry(sb, blk_en, block_size, child, name,
				name_len);
	}

	ext4_dir_set_csum(parent, (void *)b.data);
	ext4_trans_set_block_dirty(b.buf);
	r = ext4_block_set(fs->bdev, &b);

	return r;
}

int ext4_dir_find_entry(struct ext4_dir_search_result *result,
			struct ext4_inode_ref *parent, const char *name,
			uint32_t name_len)
{
	int r;
    bool indexed_miss = false;
	struct ext4_sblock *sb = &parent->fs->sb;

	/* Entry clear */
	result->block.lb_id = 0;
	result->dentry = NULL;

#if CONFIG_DIR_INDEX_ENABLE
	/* Index search */
	if ((ext4_sb_feature_com(sb, EXT4_FCOM_DIR_INDEX)) &&
	    (ext4_inode_has_flag(parent->inode, EXT4_INODE_FLAG_INDEX))) {
		r = ext4_dir_dx_find_entry(result, parent, name_len, name);
		/* Check if index is not corrupted */
		if (r != EXT4_ERR_BAD_DX_DIR) {
			if (r == EOK)
				return EOK;

			if (r != ENOENT)
				return r;

            /*
			 * Verify an indexed ENOENT with the linear directory walk.
			 * This avoids exposing a false negative to callers.
			 */
			indexed_miss = true;
		} else {
			/* Needed to clear dir index flag if corrupted */
			ext4_inode_clear_flag(parent->inode, EXT4_INODE_FLAG_INDEX);
			parent->dirty = true;

		}
	}
#endif

	/* Linear algorithm */

	uint32_t iblock;
	ext4_fsblk_t fblock;
	uint32_t block_size = ext4_sb_get_block_size(sb);
	uint64_t inode_size = ext4_inode_get_size(sb, parent->inode);
	uint32_t total_blocks = (uint32_t)(inode_size / block_size);

	/* Linear walk of every logical block. Linux dir lookup on an INDEX
	 * directory never treats htree nodes as dirents:
	 *   hole (fblock == 0)     → skip
	 *   block 0 htree root     → only "." / ".."
	 *   interior dx node       → skip
	 *   otherwise              → leaf, rec_len walk
	 */
	bool indexed = ext4_dir_iter_is_indexed(parent);

	for (iblock = 0; iblock < total_blocks; ++iblock) {
		r = ext4_fs_get_inode_dblk_idx(parent, iblock, &fblock, false);
		if (r != EOK)
			return r;
		if (fblock == 0)
			continue;

		struct ext4_block b;
		r = ext4_trans_block_get(parent->fs->bdev, &b, fblock);
		if (r != EOK)
			return r;

		struct ext4_dir_en *res_entry = NULL;

		if (ext4_dir_iblock_is_htree_root(sb, iblock, b.data, indexed)) {
			r = ext4_dir_find_in_dx_root(&b, sb, name_len, name,
						     &res_entry);
		} else if (indexed && ext4_dir_block_is_dx_node(sb, b.data)) {
			r = ext4_block_set(parent->fs->bdev, &b);
			if (r != EOK)
				return r;
			continue;
		} else {
			r = ext4_dir_find_in_block(&b, sb, name_len, name,
						   &res_entry);
		}

		if (r == EOK) {
			if (indexed_miss) {
				ext4_dbg(DEBUG_DIR_IDX,
					 DBG_WARN "HTree lookup missed an existing entry."
					 "Inode: %" PRIu32 "\n",
					 parent->index);
			}
			result->block = b;
			result->dentry = res_entry;
			return EOK;
		}

		r = ext4_block_set(parent->fs->bdev, &b);
		if (r != EOK)
			return r;
	}

	return ENOENT;
}

int ext4_dir_remove_entry(struct ext4_inode_ref *parent, const char *name,
			  uint32_t name_len)
{
	struct ext4_sblock *sb = &parent->fs->sb;
	/* Check if removing from directory */
	if (!ext4_inode_is_type(sb, parent->inode, EXT4_INODE_MODE_DIRECTORY))
		return ENOTDIR;

	/* Try to find entry */
	struct ext4_dir_search_result result;
	int rc = ext4_dir_find_entry(&result, parent, name, name_len);
	if (rc != EOK)
		return rc;

	/* Never splice rec_len inside an interior htree node.
	 * Root is OK: rmdir only zeros "." / ".." there.
	 */
	if (ext4_dir_iter_is_indexed(parent) &&
	    ext4_dir_block_is_dx_node(sb, result.block.data)) {
		ext4_dir_destroy_result(parent, &result);
		return EIO;
	}

	/* Invalidate entry */
	ext4_dir_en_set_inode(result.dentry, 0);

	/* Store entry position in block */
	uint32_t pos = (uint8_t *)result.dentry - result.block.data;

	/*
	 * If entry is not the first in block, it must be merged
	 * with previous entry
	 */
	if (pos != 0) {
		uint32_t offset = 0;

		/* Start from the first entry in block */
		struct ext4_dir_en *tmp_de =(void *)result.block.data;
		uint16_t de_len = ext4_dir_en_get_entry_len(tmp_de);

		/* Find direct predecessor of removed entry */
		while ((offset + de_len) < pos) {
			offset += ext4_dir_en_get_entry_len(tmp_de);
			tmp_de = (void *)(result.block.data + offset);
			de_len = ext4_dir_en_get_entry_len(tmp_de);
		}

		ext4_assert(de_len + offset == pos);

		/* Add to removed entry length to predecessor's length */
		uint16_t del_len;
		del_len = ext4_dir_en_get_entry_len(result.dentry);
		ext4_dir_en_set_entry_len(tmp_de, de_len + del_len);
	}

	ext4_dir_set_csum(parent,
			(struct ext4_dir_en *)result.block.data);
	ext4_trans_set_block_dirty(result.block.buf);

	return ext4_dir_destroy_result(parent, &result);
}

int ext4_dir_try_insert_entry(struct ext4_sblock *sb,
			      struct ext4_inode_ref *inode_ref,
			      struct ext4_block *dst_blk,
			      struct ext4_inode_ref *child, const char *name,
			      uint32_t name_len)
{
	/* Indexed dir: hash table / root must not be split as if they were leaves.
	 * Linear dirs still insert after "." / ".." in block 0 (no INDEX flag).
	 */
	if (ext4_dir_iter_is_indexed(inode_ref) &&
	    (ext4_dir_block_is_dx_node(sb, dst_blk->data) ||
	     ext4_dir_block_is_dx_root(sb, dst_blk->data)))
		return ENOSPC;

	/* Compute required length entry and align it to 4 bytes */
	uint32_t block_size = ext4_sb_get_block_size(sb);
	uint16_t required_len = sizeof(struct ext4_fake_dir_entry) + name_len;

	if ((required_len % 4) != 0)
		required_len += 4 - (required_len % 4);

	/* Do not split into the checksum tail — that hides the new name from find */
	uint8_t *limit = dst_blk->data + block_size;
	if (ext4_sb_feature_ro_com(sb, EXT4_FRO_COM_METADATA_CSUM))
		limit -= sizeof(struct ext4_dir_entry_tail);

	/* Initialize pointers, stop means to upper bound */
	struct ext4_dir_en *start = (void *)dst_blk->data;
	struct ext4_dir_en *stop = (void *)limit;

	/*
	 * Walk through the block and check for invalid entries
	 * or entries with free space for new entry
	 */
	while (start < stop) {
		uint32_t inode = ext4_dir_en_get_inode(start);
		uint16_t rec_len = ext4_dir_en_get_entry_len(start);
		uint8_t itype = ext4_dir_en_get_inode_type(sb, start);
		/* rec_len 常罩到块尾（含 csum tail），按 stop 截断再算空闲 */
		if ((uint8_t *)start + rec_len > (uint8_t *)stop)
			rec_len = (uint16_t)((uint8_t *)stop - (uint8_t *)start);
		if (rec_len < 8)
			break;

		/* If invalid and large enough entry, use it */
		if ((inode == 0) && (itype != EXT4_DIRENTRY_DIR_CSUM) &&
		    (rec_len >= required_len)) {
			ext4_dir_write_entry(sb, start, rec_len, child, name,
					     name_len);
			ext4_dir_set_csum(inode_ref, (void *)dst_blk->data);
			ext4_trans_set_block_dirty(dst_blk->buf);

			return EOK;
		}

		/* Valid entry, try to split it */
		if (inode != 0) {
			uint16_t used_len;
			used_len = ext4_dir_en_get_name_len(sb, start);

			uint16_t sz;
			sz = sizeof(struct ext4_fake_dir_entry) + used_len;

			if ((used_len % 4) != 0)
				sz += 4 - (used_len % 4);

			uint16_t free_space = rec_len - sz;

			/* There is free space for new entry */
			if (free_space >= required_len) {
				/* Cut tail of current entry */
				struct ext4_dir_en * new_entry;
				new_entry = (void *)((uint8_t *)start + sz);
				ext4_dir_en_set_entry_len(start, sz);
				ext4_dir_write_entry(sb, new_entry, free_space,
						     child, name, name_len);

				ext4_dir_set_csum(inode_ref,
						  (void *)dst_blk->data);
				ext4_trans_set_block_dirty(dst_blk->buf);
				return EOK;
			}
		}

		/* Jump to the next entry */
		start = (void *)((uint8_t *)start + rec_len);
	}

	/* No free space found for new entry */
	return ENOSPC;
}

int ext4_dir_find_in_block(struct ext4_block *block, struct ext4_sblock *sb,
			   size_t name_len, const char *name,
			   struct ext4_dir_en **res_entry)
{
	struct ext4_dir_en *de = (struct ext4_dir_en *)block->data;
	uint8_t *end = block->data + ext4_sb_get_block_size(sb);

	/* Linux ext4_search_dir walks only the dirent payload. The checksum
	 * tail is not a dirent (inode=0, rec_len=12, file_type=DIR_CSUM).
	 */
	if (ext4_sb_feature_ro_com(sb, EXT4_FRO_COM_METADATA_CSUM))
		end -= sizeof(struct ext4_dir_entry_tail);

	/* rec_len walk. Compare this dirent before validating rec_len, so the
	 * last entry (rec_len covers the csum tail) is not dropped.
	 */
	while ((uint8_t *)de + 8 <= end) {
		uint32_t ino = ext4_dir_en_get_inode(de);
		uint16_t el = ext4_dir_en_get_name_len(sb, de);
		uint16_t de_len = ext4_dir_en_get_entry_len(de);

		if (ino != 0 && el == name_len &&
		    (uint8_t *)de + 8 + el <= end &&
		    memcmp(name, de->name, name_len) == 0) {
			*res_entry = de;
			return EOK;
		}

		if (de_len < 8 || (uint8_t *)de + de_len > end)
			break;
		de = (struct ext4_dir_en *)((uint8_t *)de + de_len);
	}

	return ENOENT;
}

int ext4_dir_destroy_result(struct ext4_inode_ref *parent,
			    struct ext4_dir_search_result *result)
{
	if (result->block.lb_id)
		return ext4_block_set(parent->fs->bdev, &result->block);

	return EOK;
}

/**
 * @}
 */
